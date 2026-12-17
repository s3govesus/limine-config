//! Find operating systems that Limine could boot.
//!
//! Limine (v9+) reads only FAT and ISO9660 filesystems, so another OS is
//! normally booted by chainloading its EFI bootloader (`protocol: efi`)
//! from an EFI system partition. Candidates come from three sources:
//!
//! 1. Firmware boot entries (UEFI NVRAM `Boot####` variables). These are
//!    readable without root and name the partition and loader directly.
//! 2. A scan of every FAT partition's `EFI/` directory for known
//!    bootloaders. Unmounted partitions are mounted read-only through
//!    udisks, which may show a password prompt.
//! 3. Linux kernels (`vmlinuz-*`) on FAT partitions, such as a newly
//!    installed kernel on the boot partition that has no entry yet.
//!
//! Nothing here touches GTK, so it runs on a worker thread and is tested
//! on its own.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::{Entry, LimineConfig, Line, Opt};

pub const EFIVARS: &str = "/sys/firmware/efi/efivars";
const GLOBAL_VARIABLE_GUID: &str = "8be4df61-93ca-11d2-aa0d-00e098032b8c";
const FAT_TYPES: &[&str] = &["vfat", "fat", "msdos"];

const DISTRO_NAMES: &[(&str, &str)] = &[
    ("almalinux", "AlmaLinux"),
    ("arch", "Arch Linux"),
    ("centos", "CentOS"),
    ("debian", "Debian"),
    ("endeavouros", "EndeavourOS"),
    ("fedora", "Fedora"),
    ("gentoo", "Gentoo"),
    ("kali", "Kali Linux"),
    ("linuxmint", "Linux Mint"),
    ("manjaro", "Manjaro"),
    ("neon", "KDE neon"),
    ("nixos", "NixOS"),
    ("opensuse", "openSUSE"),
    ("pop", "Pop!_OS"),
    ("redhat", "Red Hat"),
    ("rocky", "Rocky Linux"),
    ("ubuntu", "Ubuntu"),
    ("void", "Void Linux"),
    ("zorin", "Zorin OS"),
];

/// Loaders to prefer within one EFI/<vendor>/ directory, best first.
const LOADER_PREFERENCE: &[&str] = &["shimx64.efi", "grubx64.efi", "systemd-bootx64.efi", "refind_x64.efi"];

// --------------------------------------------------------------------------
// Data

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Partition {
    pub device: String,
    pub fstype: Option<String>,
    pub partuuid: Option<String>,
    pub uuid: Option<String>,
    pub label: Option<String>,
    pub mountpoints: Vec<String>,
}

impl Partition {
    pub fn is_fat(&self) -> bool {
        self.fstype.as_deref().is_some_and(|f| FAT_TYPES.contains(&f))
    }

    /// GPT PARTUUIDs are full GUIDs; MBR ones look like "2c3823ad-01".
    pub fn is_gpt(&self) -> bool {
        self.partuuid.as_ref().is_some_and(|u| u.len() == 36)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    Efi,
    Linux,
}

impl Protocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Protocol::Efi => "efi",
            Protocol::Linux => "linux",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub name: String,
    pub protocol: Protocol,
    pub partition: Option<Partition>,
    /// Absolute path inside the partition, e.g. /EFI/ubuntu/shimx64.efi
    pub file: String,
    /// "firmware" or "partition scan"
    pub source: &'static str,
    pub modules: Vec<String>,
    pub cmdline: Option<String>,
    pub note: Option<String>,
    /// Filled by finalize().
    pub limine_path: Option<String>,
    pub already_configured: bool,
}

impl Candidate {
    pub fn new(name: &str, protocol: Protocol, partition: Option<&Partition>, file: &str, source: &'static str) -> Self {
        Candidate {
            name: name.into(),
            protocol,
            partition: partition.cloned(),
            file: file.into(),
            source,
            modules: vec![],
            cmdline: None,
            note: None,
            limine_path: None,
            already_configured: false,
        }
    }

    fn key(&self) -> (String, String) {
        let part = self.partition.as_ref().and_then(|p| p.partuuid.clone()).unwrap_or_default();
        (part.to_lowercase(), self.file.to_lowercase())
    }

    pub fn to_entry(&self) -> Entry {
        let path = self.limine_path.as_deref().expect("finalize() sets limine_path");
        let opt = |k: &str, v: &str| Line::Opt(Opt::new(k, v, "    "));
        let mut body = vec![opt("protocol", self.protocol.as_str()), opt("path", path)];
        if let Some(cmdline) = &self.cmdline {
            body.push(opt("cmdline", cmdline));
        }
        let prefix = path.split_once(':').map_or("boot()", |(p, _)| p);
        for m in &self.modules {
            body.push(opt("module_path", &format!("{prefix}:{m}")));
        }
        Entry::new(&self.name, body)
    }
}

// --------------------------------------------------------------------------
// Partitions

pub fn list_partitions() -> Result<Vec<Partition>, String> {
    let out = Command::new("lsblk")
        .args(["-J", "-o", "PATH,FSTYPE,PARTUUID,UUID,LABEL,MOUNTPOINTS"])
        .output()
        .map_err(|e| format!("lsblk: {e}"))?;
    if !out.status.success() {
        return Err(format!("lsblk: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    parse_lsblk(&String::from_utf8_lossy(&out.stdout))
}

pub fn parse_lsblk(text: &str) -> Result<Vec<Partition>, String> {
    use serde_json::Value;
    fn s(v: &Value, k: &str) -> Option<String> {
        v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from)
    }
    fn walk(devices: &[Value], out: &mut Vec<Partition>) {
        for d in devices {
            out.push(Partition {
                device: s(d, "path").unwrap_or_default(),
                fstype: s(d, "fstype"),
                partuuid: s(d, "partuuid").map(|u| u.to_lowercase()),
                uuid: s(d, "uuid"),
                label: s(d, "label"),
                mountpoints: d
                    .get("mountpoints")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
                    .unwrap_or_default(),
            });
            if let Some(children) = d.get("children").and_then(Value::as_array) {
                walk(children, out);
            }
        }
    }
    let v: Value = serde_json::from_str(text).map_err(|e| format!("lsblk output: {e}"))?;
    let mut out = vec![];
    walk(v.get("blockdevices").and_then(Value::as_array).map_or(&[][..], |a| a), &mut out);
    Ok(out)
}

/// The partition whose filesystem holds `path`.
pub fn partition_of<'a>(path: &Path, partitions: &'a [Partition]) -> Option<&'a Partition> {
    let out = Command::new("findmnt").args(["-no", "SOURCE", "-T"]).arg(path).output().ok()?;
    let source = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let source = source.split('[').next().unwrap_or(&source); // btrfs subvolume suffix
    partitions.iter().find(|p| p.device == source)
}

// --------------------------------------------------------------------------
// Source 1: firmware boot entries

#[derive(Debug, PartialEq)]
pub struct LoadOption {
    pub description: String,
    pub active: bool,
    pub partuuid: Option<String>,
    pub file: Option<String>,
}

/// Decode a NUL-terminated UTF-16LE string; return it and bytes consumed.
fn utf16z(data: &[u8]) -> (String, usize) {
    let units: Vec<u16> = data.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    let end = units.iter().position(|&u| u == 0);
    let s = String::from_utf16_lossy(&units[..end.unwrap_or(units.len())]);
    (s, end.map_or(data.len(), |e| e * 2 + 2))
}

fn guid_from_le(b: &[u8]) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        u16::from_le_bytes([b[4], b[5]]),
        u16::from_le_bytes([b[6], b[7]]),
        b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

fn u16_at(d: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(d.get(i..i + 2)?.try_into().ok()?))
}

fn u32_at(d: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(i..i + 4)?.try_into().ok()?))
}

/// Parse an EFI_LOAD_OPTION (the bytes of a Boot#### variable, without
/// efivarfs's 4-byte attribute prefix).
pub fn parse_load_option(data: &[u8]) -> Option<LoadOption> {
    let attributes = u32_at(data, 0)?;
    let path_len = u16_at(data, 4)? as usize;
    let (description, used) = utf16z(data.get(6..)?);
    let start = 6 + used;
    let paths = data.get(start..(start + path_len).min(data.len()))?;

    let (mut partuuid, mut file) = (None, None);
    let mut pos = 0;
    while pos + 4 <= paths.len() {
        let (node_type, sub_type) = (paths[pos], paths[pos + 1]);
        let length = u16_at(paths, pos + 2)? as usize;
        if length < 4 || pos + length > paths.len() {
            break;
        }
        let node = &paths[pos..pos + length];
        match (node_type, sub_type) {
            (0x7f, 0xff) => break, // end of path
            (4, 1) if length >= 42 => {
                // Hard drive: partition number, start, size, signature, MBR type, signature type
                let part_num = u32_at(node, 4)?;
                let signature = &node[24..40];
                partuuid = match node[41] {
                    2 => Some(guid_from_le(signature)),
                    1 => Some(format!("{:08x}-{:02x}", u32_at(signature, 0)?, part_num)),
                    _ => None,
                };
            }
            (4, 4) => {
                // File path
                let f = utf16z(&node[4..]).0.replace('\\', "/");
                file = Some(if f.starts_with('/') { f } else { format!("/{f}") });
            }
            _ => {}
        }
        pos += length;
    }
    Some(LoadOption { description, active: attributes & 1 != 0, partuuid, file })
}

pub fn firmware_candidates(partitions: &[Partition], efivars: &Path) -> Vec<Candidate> {
    let by_uuid: HashMap<&str, &Partition> =
        partitions.iter().filter_map(|p| Some((p.partuuid.as_deref()?, p))).collect();
    let suffix = format!("-{GLOBAL_VARIABLE_GUID}");
    let mut vars: Vec<PathBuf> = std::fs::read_dir(efivars)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            name.strip_suffix(&suffix).and_then(|n| n.strip_prefix("Boot")).is_some_and(|n| {
                n.len() == 4 && n.chars().all(|c| c.is_ascii_hexdigit())
            })
        })
        .collect();
    vars.sort();

    let mut found = vec![];
    for var in vars {
        let Some(opt) = std::fs::read(&var).ok().and_then(|d| parse_load_option(d.get(4..)?)) else {
            continue;
        };
        // Network boot, firmware apps and removable-media placeholders have no file.
        let (Some(partuuid), Some(file)) = (opt.partuuid, opt.file) else { continue };
        if format!("{}{}", opt.description, file).to_lowercase().contains("limine") {
            continue;
        }
        let part = by_uuid.get(partuuid.to_lowercase().as_str()).copied();
        if let Some(mp) = part.and_then(|p| p.mountpoints.first())
            && is_limine(&Path::new(mp).join(file.trim_start_matches('/'))) {
                continue;
            }
        let name = match opt.description.trim() {
            "" => file.rsplit('/').next().unwrap_or(&file).to_string(),
            d => d.to_string(),
        };
        let mut c = Candidate::new(&name, Protocol::Efi, part, &file, "firmware");
        if part.is_none() {
            c.note = Some("Partition not found on this machine".into());
        }
        found.push(c);
    }
    found
}

// --------------------------------------------------------------------------
// Sources 2 & 3: scanning FAT partitions

fn title_case(s: &str) -> String {
    s.split(['_', ' '])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_uppercase().chain(c).collect::<String>()).unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').map_or(name, |(s, _)| s)
}

/// Pick bootable OS loaders from paths found on a FAT partition. Returns
/// (name, path) pairs. Paths are absolute within the partition and keep
/// their original case.
pub fn classify_efi_files(files: &[String]) -> Vec<(String, String)> {
    // vendor dir -> lowercase file name -> original path (sorted for stable output)
    let mut by_dir: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>> =
        Default::default();
    for f in files {
        let parts: Vec<String> = f.trim_start_matches('/').split('/').map(str::to_lowercase).collect();
        if parts == ["efi", "microsoft", "boot", "bootmgfw.efi"] {
            // Windows keeps its loader one level deeper than everyone else.
            by_dir.entry("microsoft".into()).or_default().insert("bootmgfw.efi".into(), f.clone());
        } else if parts.len() == 3 && parts[0] == "efi" && parts[2].ends_with(".efi") {
            by_dir.entry(parts[1].clone()).or_default().insert(parts[2].clone(), f.clone());
        }
    }

    let mut results = vec![];
    for (vendor, loaders) in &by_dir {
        match vendor.as_str() {
            "boot" | "limine" => {}
            "microsoft" => {
                if let Some(p) = loaders.get("bootmgfw.efi") {
                    results.push(("Windows".to_string(), p.clone()));
                }
            }
            "linux" => {
                // unified kernel images
                for p in loaders.values() {
                    results.push((format!("Linux ({})", stem(p)), p.clone()));
                }
            }
            _ => {
                if let Some(p) = LOADER_PREFERENCE.iter().find_map(|l| loaders.get(*l)) {
                    let name = match vendor.as_str() {
                        "systemd" => "systemd-boot".to_string(),
                        "refind" => "rEFInd".to_string(),
                        v => DISTRO_NAMES
                            .iter()
                            .find(|(k, _)| *k == v)
                            .map_or_else(|| title_case(v), |(_, n)| n.to_string()),
                    };
                    results.push((name, p.clone()));
                }
            }
        }
    }

    // The removable-media fallback loader, only if nothing better is here.
    if results.is_empty()
        && let Some(f) = files.iter().find(|f| f.eq_ignore_ascii_case("/efi/boot/bootx64.efi")) {
            results.push(("Fallback bootloader".to_string(), f.clone()));
        }
    results
}

/// Find Linux kernels and their initramfs/microcode at the root of a FAT
/// partition. Returns (name, kernel path, module paths).
pub fn classify_kernels(files: &[String]) -> Vec<(String, String, Vec<String>)> {
    let lower: HashMap<String, &String> = files.iter().map(|f| (f.to_lowercase(), f)).collect();
    let ucode: Vec<String> =
        ["/amd-ucode.img", "/intel-ucode.img"].iter().filter_map(|u| lower.get(*u).map(|f| (*f).clone())).collect();
    let mut kernels: Vec<&String> = files.iter().filter(|f| f.starts_with("/vmlinuz-") && f.matches('/').count() == 1).collect();
    kernels.sort();
    kernels
        .into_iter()
        .map(|k| {
            let flavour = &k["/vmlinuz-".len()..];
            let initrd = lower
                .get(&format!("/initramfs-{flavour}.img").to_lowercase())
                .or_else(|| lower.get(&format!("/initrd.img-{flavour}").to_lowercase()));
            let mut modules = ucode.clone();
            modules.extend(initrd.map(|f| (*f).clone()));
            (format!("Linux ({flavour})"), k.clone(), modules)
        })
        .collect()
}

/// Files at the root and up to three levels under EFI/, as "/path" strings.
fn list_files(root: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, depth: usize, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_file() {
                if let Ok(rel) = p.strip_prefix(root) {
                    out.push(format!("/{}", rel.to_string_lossy()));
                }
            } else if ft.is_dir() && depth > 1 {
                walk(root, &p, depth - 1, out);
            }
        }
    }
    let mut out = vec![];
    walk(root, root, 1, &mut out);
    if let Ok(rd) = std::fs::read_dir(root) {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().eq_ignore_ascii_case("efi") && e.path().is_dir() {
                walk(root, &e.path(), 3, &mut out);
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

fn is_limine(path: &Path) -> bool {
    std::fs::read(path)
        .map(|data| data.windows(6).any(|w| w.eq_ignore_ascii_case(b"limine")))
        .unwrap_or(false)
}

/// Mount read-only through udisks. Returns the mountpoint, or None.
fn mount(part: &Partition) -> Option<String> {
    let out = Command::new("udisksctl").args(["mount", "-b", &part.device, "-o", "ro"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    // "Mounted /dev/x at /run/media/user/LABEL" (older versions end with ".")
    let text = String::from_utf8_lossy(&out.stdout);
    let at = text.trim().rsplit_once(" at ")?.1;
    Some(at.trim_end_matches('.').to_string())
}

fn unmount(part: &Partition) {
    let _ = Command::new("udisksctl").args(["unmount", "-b", &part.device]).output();
}

/// Candidates on one mounted partition. Paths of Limine's own binaries are
/// added to `limine_keys` so firmware entries for them can be dropped.
pub fn scan_partition(part: &Partition, root: &Path, limine_keys: &mut HashSet<(String, String)>) -> Vec<Candidate> {
    let files = list_files(root);
    let on_disk = |f: &str| root.join(f.trim_start_matches('/'));
    if let Some(uuid) = &part.partuuid {
        for f in files.iter().filter(|f| f.to_lowercase().ends_with(".efi")) {
            if is_limine(&on_disk(f)) {
                limine_keys.insert((uuid.clone(), f.to_lowercase()));
            }
        }
    }
    let mut found = vec![];
    for (name, f) in classify_efi_files(&files) {
        if !is_limine(&on_disk(&f)) {
            found.push(Candidate::new(&name, Protocol::Efi, Some(part), &f, "partition scan"));
        }
    }
    for (name, kernel, modules) in classify_kernels(&files) {
        let mut c = Candidate::new(&name, Protocol::Linux, Some(part), &kernel, "partition scan");
        c.modules = modules;
        c.cmdline = Some(String::new());
        found.push(c);
    }
    found
}

pub fn scan_partitions(
    partitions: &[Partition],
    mount_unmounted: bool,
    log: &dyn Fn(String),
    limine_keys: &mut HashSet<(String, String)>,
) -> Vec<Candidate> {
    let mut found = vec![];
    for part in partitions.iter().filter(|p| p.is_fat()) {
        if let Some(mp) = part.mountpoints.first() {
            log(format!("Scanning {}", part.device));
            found.extend(scan_partition(part, Path::new(mp), limine_keys));
        } else if mount_unmounted {
            log(format!("Mounting {}", part.device));
            match mount(part) {
                Some(mp) => {
                    found.extend(scan_partition(part, Path::new(&mp), limine_keys));
                    unmount(part);
                }
                None => log(format!("Could not mount {}", part.device)),
            }
        }
    }
    found
}

// --------------------------------------------------------------------------
// Matching against limine.conf

/// The Limine path for a candidate's file, or Err(reason).
pub fn limine_path_for(cand: &Candidate, boot: Option<&Partition>) -> Result<String, String> {
    let part = cand.partition.as_ref().ok_or("Partition not found")?;
    if boot.is_some_and(|b| b.device == part.device) {
        Ok(format!("boot():{}", cand.file))
    } else if part.is_gpt() {
        Ok(format!("guid({}):{}", part.partuuid.as_deref().unwrap_or_default(), cand.file))
    } else if let Some(label) = &part.label {
        Ok(format!("fslabel({label}):{}", cand.file))
    } else {
        Err("MBR partition without a filesystem label: give it a label to boot it from Limine".into())
    }
}

/// Split "kind(arg):/file" into its parts.
fn split_limine_path(path: &str) -> Option<(String, String, String)> {
    let path = path.trim();
    let open = path.find('(')?;
    let close = open + path[open..].find(')')?;
    let file = path[close + 1..].strip_prefix(':')?;
    Some((path[..open].to_lowercase(), path[open + 1..close].to_lowercase(), file.to_string()))
}

/// (partuuid, lowercased file) for every entry path in the config.
pub fn configured_keys(cfg: &LimineConfig, partitions: &[Partition], boot: Option<&Partition>) -> HashSet<(String, String)> {
    let mut keys = HashSet::new();
    for entry in &cfg.entries {
        let Some((kind, arg, file)) = entry.get("path").or(entry.get("image_path")).and_then(split_limine_path) else {
            continue;
        };
        let lc = |o: &Option<String>| o.as_deref().unwrap_or_default().to_lowercase();
        let part = match kind.as_str() {
            "boot" => boot,
            "guid" | "uuid" => partitions.iter().find(|p| lc(&p.partuuid) == arg || lc(&p.uuid) == arg),
            "fslabel" => partitions.iter().find(|p| lc(&p.label) == arg),
            _ => None,
        };
        if let Some(uuid) = part.and_then(|p| p.partuuid.as_ref()) {
            keys.insert((uuid.to_lowercase(), file.to_lowercase()));
        }
    }
    keys
}

/// The cmdline of the first existing Linux entry, to seed new ones.
pub fn default_cmdline(cfg: &LimineConfig) -> Option<String> {
    cfg.entries
        .iter()
        .filter(|e| e.get("protocol").is_some_and(|p| p.eq_ignore_ascii_case("linux")))
        .find_map(|e| e.get("cmdline").filter(|c| !c.is_empty()).map(String::from))
}

/// Deduplicate, work out Limine paths, and flag what is already configured.
pub fn finalize(
    candidates: Vec<Candidate>,
    cfg: &LimineConfig,
    partitions: &[Partition],
    boot: Option<&Partition>,
) -> Vec<Candidate> {
    let configured = configured_keys(cfg, partitions, boot);
    let seed_cmdline = default_cmdline(cfg);
    let mut result: Vec<Candidate> = vec![];
    let mut seen: HashMap<(String, String), usize> = HashMap::new();
    for mut cand in candidates {
        let key = cand.key();
        if let Some(&i) = seen.get(&key) {
            // Prefer the firmware's description over our guess at a name.
            if cand.source == "firmware" {
                result[i].name = cand.name;
            }
            continue;
        }
        match limine_path_for(&cand, boot) {
            Ok(p) => cand.limine_path = Some(p),
            Err(reason) => {
                cand.note.get_or_insert(reason);
            }
        }
        cand.already_configured = configured.contains(&key);
        if cand.protocol == Protocol::Linux {
            let on_boot = boot.is_some_and(|b| cand.partition.as_ref().is_some_and(|p| p.device == b.device));
            match (&seed_cmdline, on_boot) {
                (Some(c), true) => {
                    cand.cmdline = Some(c.clone());
                    cand.note.get_or_insert("Kernel command line copied from an existing entry".into());
                }
                _ => {
                    cand.note.get_or_insert("Needs a kernel command line (root=…) before it will boot".into());
                }
            }
        }
        seen.insert(key, result.len());
        result.push(cand);
    }
    result
}

/// Run every source. Blocking: call from a worker thread.
pub fn discover(
    cfg: &LimineConfig,
    config_path: Option<&Path>,
    mount_unmounted: bool,
    log: &dyn Fn(String),
) -> Result<Vec<Candidate>, String> {
    let partitions = list_partitions()?;
    let boot = config_path.and_then(|p| partition_of(p, &partitions));
    log("Reading firmware boot entries".into());
    let mut candidates = firmware_candidates(&partitions, Path::new(EFIVARS));
    let mut limine_keys = HashSet::new();
    candidates.extend(scan_partitions(&partitions, mount_unmounted, log, &mut limine_keys));
    candidates.retain(|c| !limine_keys.contains(&c.key()));
    Ok(finalize(candidates, cfg, &partitions, boot))
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIN_GUID: &str = "572231d9-a1a6-4a91-9c1b-4f2cb18df324";

    fn guid_to_le(g: &str) -> Vec<u8> {
        let hex: String = g.chars().filter(|c| *c != '-').collect();
        let b: Vec<u8> = (0..16).map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap()).collect();
        let mut out = vec![b[3], b[2], b[1], b[0], b[5], b[4], b[7], b[6]];
        out.extend_from_slice(&b[8..]);
        out
    }

    /// Build EFI_LOAD_OPTION bytes the way firmware stores them.
    fn load_option(description: &str, gpt: Option<&str>, mbr: Option<(u32, u32)>, file: Option<&str>) -> Vec<u8> {
        let mut paths = vec![];
        if gpt.is_some() || mbr.is_some() {
            let (sig, part_num, sig_type) = match (gpt, mbr) {
                (Some(g), _) => (guid_to_le(g), 1u32, 2u8),
                (_, Some((disk, n))) => {
                    let mut s = disk.to_le_bytes().to_vec();
                    s.resize(16, 0);
                    (s, n, 1u8)
                }
                _ => unreachable!(),
            };
            paths.extend([4, 1]);
            paths.extend(42u16.to_le_bytes());
            paths.extend(part_num.to_le_bytes());
            paths.extend(2048u64.to_le_bytes());
            paths.extend(1000u64.to_le_bytes());
            paths.extend(sig);
            paths.extend([2, sig_type]);
        }
        if let Some(f) = file {
            let mut raw: Vec<u8> = f.replace('/', "\\").encode_utf16().flat_map(u16::to_le_bytes).collect();
            raw.extend([0, 0]);
            paths.extend([4, 4]);
            paths.extend((4 + raw.len() as u16).to_le_bytes());
            paths.extend(raw);
        }
        paths.extend([0x7f, 0xff, 4, 0]);
        let mut out = 1u32.to_le_bytes().to_vec();
        out.extend((paths.len() as u16).to_le_bytes());
        out.extend(description.encode_utf16().flat_map(u16::to_le_bytes));
        out.extend([0, 0]);
        out.extend(paths);
        out
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn load_option_gpt() {
        let opt = parse_load_option(&load_option(
            "Windows Boot Manager",
            Some(WIN_GUID),
            None,
            Some("/EFI/Microsoft/Boot/bootmgfw.efi"),
        ))
        .unwrap();
        assert_eq!(opt.description, "Windows Boot Manager");
        assert_eq!(opt.partuuid.as_deref(), Some(WIN_GUID));
        assert_eq!(opt.file.as_deref(), Some("/EFI/Microsoft/Boot/bootmgfw.efi"));
        assert!(opt.active);
    }

    #[test]
    fn load_option_mbr_matches_lsblk_format() {
        let opt = parse_load_option(&load_option("ubuntu", None, Some((0x2C3823AD, 1)), Some("/EFI/ubuntu/shimx64.efi"))).unwrap();
        assert_eq!(opt.partuuid.as_deref(), Some("2c3823ad-01"));
    }

    #[test]
    fn load_option_without_disk() {
        let opt = parse_load_option(&load_option("UEFI PXE", None, None, None)).unwrap();
        assert_eq!(opt.partuuid, None);
        assert_eq!(opt.file, None);
    }

    #[test]
    fn load_option_truncated_does_not_panic() {
        let data = load_option("Windows", Some(WIN_GUID), None, Some("/EFI/x.efi"));
        for n in 0..data.len() {
            let _ = parse_load_option(&data[..n]);
        }
    }

    #[test]
    fn efi_loaders() {
        let files = strings(&[
            "/EFI/Microsoft/Boot/bootmgfw.efi",
            "/EFI/Microsoft/Boot/memtest.efi",
            "/EFI/ubuntu/grubx64.efi",
            "/EFI/ubuntu/shimx64.efi",
            "/EFI/ubuntu/mmx64.efi",
            "/EFI/limine/BOOTX64.EFI",
            "/EFI/BOOT/BOOTX64.EFI",
            "/EFI/Linux/arch-linux.efi",
            "/EFI/someos/grubx64.efi",
        ]);
        let got = classify_efi_files(&files);
        let want: Vec<(String, String)> = [
            ("Linux (arch-linux)", "/EFI/Linux/arch-linux.efi"),
            ("Windows", "/EFI/Microsoft/Boot/bootmgfw.efi"),
            ("Someos", "/EFI/someos/grubx64.efi"),
            ("Ubuntu", "/EFI/ubuntu/shimx64.efi"),
        ]
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
        assert_eq!(got, want);
    }

    #[test]
    fn fallback_only_when_nothing_else() {
        assert_eq!(
            classify_efi_files(&strings(&["/EFI/BOOT/BOOTX64.EFI"])),
            [("Fallback bootloader".to_string(), "/EFI/BOOT/BOOTX64.EFI".to_string())]
        );
    }

    #[test]
    fn kernels() {
        let files = strings(&[
            "/vmlinuz-linux",
            "/initramfs-linux.img",
            "/initramfs-linux-fallback.img",
            "/amd-ucode.img",
            "/vmlinuz-linux-lts",
            "/EFI/BOOT/BOOTX64.EFI",
        ]);
        assert_eq!(
            classify_kernels(&files),
            [
                ("Linux (linux)".into(), "/vmlinuz-linux".into(), strings(&["/amd-ucode.img", "/initramfs-linux.img"])),
                ("Linux (linux-lts)".into(), "/vmlinuz-linux-lts".into(), strings(&["/amd-ucode.img"])),
            ]
        );
    }

    #[test]
    fn lsblk_json() {
        let json = r#"{"blockdevices":[{"path":"/dev/nvme1n1","fstype":null,"partuuid":null,"uuid":null,"label":null,
            "mountpoints":[null],"children":[{"path":"/dev/nvme1n1p1","fstype":"vfat",
            "partuuid":"572231D9-A1A6-4A91-9C1B-4F2CB18DF324","uuid":"F8EE-693E","label":null,"mountpoints":[null]}]}]}"#;
        let parts = parse_lsblk(json).unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[1].partuuid.as_deref(), Some(WIN_GUID));
        assert!(parts[1].is_fat() && parts[1].is_gpt() && parts[1].mountpoints.is_empty());
    }

    fn part(device: &str, partuuid: &str, mounted: bool) -> Partition {
        Partition {
            device: device.into(),
            fstype: Some("vfat".into()),
            partuuid: Some(partuuid.into()),
            uuid: None,
            label: None,
            mountpoints: if mounted { vec!["/boot".into()] } else { vec![] },
        }
    }

    struct Fixture {
        cfg: LimineConfig,
        parts: Vec<Partition>,
    }

    impl Fixture {
        fn new() -> Self {
            let cfg = LimineConfig::parse(&format!(
                "timeout: 5\n\n/Arch Linux\n    protocol: linux\n    path: boot():/vmlinuz-linux\n    \
                 cmdline: root=PARTUUID=2c3823ad-02 rw\n\n/Windows\n    protocol: efi\n    \
                 path: guid({WIN_GUID}):/EFI/Microsoft/Boot/bootmgfw.efi\n"
            ));
            let parts = vec![
                part("/dev/nvme0n1p1", "2c3823ad-01", true),
                part("/dev/nvme1n1p1", WIN_GUID, false),
                part("/dev/sdb1", "deadbeef-01", false),
            ];
            Fixture { cfg, parts }
        }
        fn boot(&self) -> &Partition {
            &self.parts[0]
        }
        fn win(&self) -> &Partition {
            &self.parts[1]
        }
        fn finalize(&self, c: Vec<Candidate>) -> Vec<Candidate> {
            finalize(c, &self.cfg, &self.parts, Some(self.boot()))
        }
    }

    #[test]
    fn already_configured_is_case_insensitive() {
        let f = Fixture::new();
        let out = f.finalize(vec![Candidate::new(
            "Windows Boot Manager",
            Protocol::Efi,
            Some(f.win()),
            "/EFI/MICROSOFT/BOOT/BOOTMGFW.EFI",
            "firmware",
        )]);
        assert!(out[0].already_configured);
    }

    #[test]
    fn dedupes_and_prefers_firmware_name() {
        let f = Fixture::new();
        let out = f.finalize(vec![
            Candidate::new("Ubuntu", Protocol::Efi, Some(f.win()), "/EFI/ubuntu/shimx64.efi", "partition scan"),
            Candidate::new("ubuntu", Protocol::Efi, Some(f.win()), "/EFI/ubuntu/shimx64.efi", "firmware"),
        ]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].name, "ubuntu");
        assert_eq!(out[0].limine_path.as_deref(), Some(format!("guid({WIN_GUID}):/EFI/ubuntu/shimx64.efi").as_str()));
        assert!(!out[0].already_configured);
    }

    #[test]
    fn boot_partition_uses_boot_and_copies_cmdline() {
        let f = Fixture::new();
        let mut c = Candidate::new("Linux (linux-lts)", Protocol::Linux, Some(f.boot()), "/vmlinuz-linux-lts", "partition scan");
        c.modules = vec!["/initramfs-linux-lts.img".into()];
        c.cmdline = Some(String::new());
        let out = f.finalize(vec![c]);
        assert_eq!(out[0].limine_path.as_deref(), Some("boot():/vmlinuz-linux-lts"));
        assert_eq!(out[0].cmdline.as_deref(), Some("root=PARTUUID=2c3823ad-02 rw"));
        assert_eq!(out[0].to_entry().get("module_path"), Some("boot():/initramfs-linux-lts.img"));
    }

    #[test]
    fn mbr_without_label_is_unusable() {
        let f = Fixture::new();
        let out = f.finalize(vec![Candidate::new("Fallback", Protocol::Efi, Some(&f.parts[2]), "/EFI/BOOT/BOOTX64.EFI", "partition scan")]);
        assert_eq!(out[0].limine_path, None);
        assert!(out[0].note.as_deref().unwrap().contains("label"));
    }

    #[test]
    fn added_entry_renders() {
        let mut f = Fixture::new();
        let out = f.finalize(vec![Candidate::new("Ubuntu", Protocol::Efi, Some(f.win()), "/EFI/ubuntu/shimx64.efi", "partition scan")]);
        f.cfg.add_entry(out[0].to_entry());
        assert!(f.cfg.render().ends_with(&format!(
            "bootmgfw.efi\n\n/Ubuntu\n    protocol: efi\n    path: guid({WIN_GUID}):/EFI/ubuntu/shimx64.efi\n"
        )));
    }
}
