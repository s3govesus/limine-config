//! Round-trip parser for Limine's `limine.conf`.
//!
//! Format summary (see Limine's CONFIG.md):
//!
//! * Lines before the first entry hold global options (`key: value`),
//!   macros (`${NAME}=value`), comments (`#`) and blank lines.
//! * An entry starts with a header of one or more slashes: `/Name` is a
//!   top-level entry, `//Name` is nested one level under the previous `/`
//!   entry, and so on. A `+` right after the slashes (`/+Name`) makes a
//!   directory start expanded.
//! * Every line after a header, up to the next header, belongs to that
//!   entry. Indentation is cosmetic.
//!
//! Lines the user does not touch are written back exactly as read, so
//! comments, spacing and ordering survive a load/save cycle.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub const CANDIDATE_PATHS: &[&str] = &[
    "/boot/limine/limine.conf",
    "/boot/limine.conf",
    "/boot/EFI/limine/limine.conf",
    "/boot/EFI/BOOT/limine.conf",
    "/efi/limine/limine.conf",
    "/efi/limine.conf",
    "/efi/EFI/limine/limine.conf",
    "/efi/EFI/BOOT/limine.conf",
];

/// The first limine.conf found in the usual locations.
pub fn find_config() -> Option<PathBuf> {
    CANDIDATE_PATHS.iter().map(PathBuf::from).find(|p| p.is_file())
}

/// Usual locations we aren't allowed to look in, e.g. because /boot is
/// mounted root-only. A config may be there, but only root can tell.
pub fn hidden_candidates() -> Vec<PathBuf> {
    CANDIDATE_PATHS
        .iter()
        .map(PathBuf::from)
        .filter(|p| std::fs::metadata(p).is_err_and(|e| e.kind() == ErrorKind::PermissionDenied))
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Opt {
    pub key: String,
    pub value: String,
    indent: String,
    /// The original line; `None` once modified.
    raw: Option<String>,
}

impl Opt {
    pub fn new(key: &str, value: &str, indent: &str) -> Self {
        Opt { key: key.into(), value: value.into(), indent: indent.into(), raw: None }
    }

    fn render(&self) -> String {
        match &self.raw {
            Some(raw) => raw.clone(),
            None => format!("{}{}: {}", self.indent, self.key, self.value),
        }
    }

    pub fn set(&mut self, value: &str) {
        if value != self.value {
            self.value = value.into();
            self.raw = None;
        }
    }
}

/// A line inside the head or an entry: a parsed option, or a verbatim
/// string (comment, blank line, macro, or anything not understood).
#[derive(Clone, Debug, PartialEq)]
pub enum Line {
    Opt(Opt),
    Raw(String),
}

impl Line {
    fn render(&self) -> String {
        match self {
            Line::Opt(o) => o.render(),
            Line::Raw(s) => s.clone(),
        }
    }

    fn is_blank(&self) -> bool {
        matches!(self, Line::Raw(s) if s.trim().is_empty())
    }
}

fn parse_option(line: &str) -> Option<Opt> {
    let body = line.trim_start();
    let indent = &line[..line.len() - body.len()];
    let key_len = body.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(body.len());
    if key_len == 0 {
        return None;
    }
    let rest = body[key_len..].trim_start();
    let value = rest.strip_prefix(':')?;
    let value = value.strip_prefix(|c: char| c.is_whitespace()).unwrap_or(value);
    Some(Opt {
        key: body[..key_len].into(),
        value: value.trim_end().into(),
        indent: indent.into(),
        raw: Some(line.into()),
    })
}

fn parse_body_line(line: &str) -> Line {
    let t = line.trim();
    if t.is_empty() || t.starts_with('#') || t.starts_with("${") {
        return Line::Raw(line.into());
    }
    match parse_option(line) {
        Some(o) => Line::Opt(o),
        None => Line::Raw(line.into()),
    }
}

fn find<'a>(lines: &'a [Line], key: &str) -> Option<&'a Opt> {
    lines.iter().find_map(|l| match l {
        Line::Opt(o) if o.key.eq_ignore_ascii_case(key) => Some(o),
        _ => None,
    })
}

fn find_index(lines: &[Line], key: &str) -> Option<usize> {
    lines.iter().position(|l| matches!(l, Line::Opt(o) if o.key.eq_ignore_ascii_case(key)))
}

/// Set key in lines, inserting after the last option if it is missing.
fn set_in(lines: &mut Vec<Line>, key: &str, value: &str, default_indent: &str) {
    if let Some(i) = find_index(lines, key) {
        if let Line::Opt(o) = &mut lines[i] {
            o.set(value);
        }
        return;
    }
    let last = lines.iter().rposition(|l| matches!(l, Line::Opt(_)));
    let indent = match last.map(|i| &lines[i]) {
        Some(Line::Opt(o)) => o.indent.clone(),
        _ => default_indent.to_string(),
    };
    let at = last.map_or(0, |i| i + 1);
    lines.insert(at, Line::Opt(Opt::new(key, value, &indent)));
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub depth: usize,
    pub expanded: bool,
    pub body: Vec<Line>,
    header_raw: Option<String>,
}

impl Entry {
    pub fn new(name: &str, body: Vec<Line>) -> Self {
        Entry { name: name.into(), depth: 1, expanded: false, body, header_raw: None }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        find(&self.body, key).map(|o| o.value.as_str())
    }

    #[allow(dead_code)] // not used by the UI yet
    pub fn set(&mut self, key: &str, value: &str) {
        set_in(&mut self.body, key, value, "    ");
    }

    /// (index into body, option) for every option line.
    pub fn options(&self) -> impl Iterator<Item = (usize, &Opt)> {
        self.body.iter().enumerate().filter_map(|(i, l)| match l {
            Line::Opt(o) => Some((i, o)),
            _ => None,
        })
    }

    /// Change the value of the option at body index `i`.
    pub fn set_option_at(&mut self, i: usize, value: &str) {
        if let Some(Line::Opt(o)) = self.body.get_mut(i) {
            o.set(value);
        }
    }

    /// An entry with no protocol is a directory (submenu) in Limine.
    pub fn is_directory(&self) -> bool {
        self.get("protocol").is_none()
    }

    pub fn rename(&mut self, name: &str) {
        if name != self.name {
            self.name = name.into();
            self.header_raw = None;
        }
    }

    fn render_into(&self, out: &mut Vec<String>) {
        out.push(match &self.header_raw {
            Some(h) => h.clone(),
            None => format!("{}{}{}", "/".repeat(self.depth), if self.expanded { "+" } else { "" }, self.name),
        });
        out.extend(self.body.iter().map(Line::render));
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LimineConfig {
    pub head: Vec<Line>,
    pub entries: Vec<Entry>,
    trailing_newline: bool,
}

impl LimineConfig {
    pub fn parse(text: &str) -> Self {
        let mut cfg = LimineConfig { head: vec![], entries: vec![], trailing_newline: text.ends_with('\n') };
        for line in text.lines() {
            if line.starts_with('/') {
                let slashes = line.len() - line.trim_start_matches('/').len();
                let rest = &line[slashes..];
                let (expanded, name) = match rest.strip_prefix('+') {
                    Some(n) => (true, n),
                    None => (false, rest),
                };
                cfg.entries.push(Entry {
                    name: name.into(),
                    depth: slashes,
                    expanded,
                    body: vec![],
                    header_raw: Some(line.into()),
                });
            } else {
                let parsed = parse_body_line(line);
                match cfg.entries.last_mut() {
                    Some(e) => e.body.push(parsed),
                    None => cfg.head.push(parsed),
                }
            }
        }
        cfg
    }

    pub fn load(path: &Path) -> std::io::Result<Self> {
        Ok(Self::parse(&std::fs::read_to_string(path)?))
    }

    pub fn render(&self) -> String {
        let mut lines: Vec<String> = self.head.iter().map(Line::render).collect();
        for e in &self.entries {
            e.render_into(&mut lines);
        }
        let mut text = lines.join("\n");
        if self.trailing_newline {
            text.push('\n');
        }
        text
    }

    // ---- global options ------------------------------------------------

    pub fn get(&self, key: &str) -> Option<&str> {
        find(&self.head, key).map(|o| o.value.as_str())
    }

    pub fn set(&mut self, key: &str, value: &str) {
        set_in(&mut self.head, key, value, "");
    }

    pub fn remove(&mut self, key: &str) {
        if let Some(i) = find_index(&self.head, key) {
            self.head.remove(i);
        }
    }

    // ---- adding / removing entries -------------------------------------

    /// Append an entry, separated from the previous one by a blank line.
    pub fn add_entry(&mut self, entry: Entry) {
        self.insert_entries(self.entries.len(), vec![entry]);
    }

    /// Insert entries before index `at`, keeping default_entry on the same
    /// entry. Each inserted entry with options gets a blank line after it;
    /// an empty directory header runs straight into its children.
    pub fn insert_entries(&mut self, at: usize, mut new: Vec<Entry>) {
        if new.is_empty() {
            return;
        }
        let n = new.len();
        for e in &mut new {
            if e.body.last().is_some_and(|l| !l.is_blank()) {
                e.body.push(Line::Raw(String::new()));
            }
        }
        self.trailing_newline = true;
        if self.entries.is_empty() {
            if self.head.last().is_some_and(|l| !l.is_blank()) {
                self.head.push(Line::Raw(String::new()));
            }
            self.entries = new;
            self.close_tail(0);
            return;
        }

        let default = self.get("default_entry").and(self.default_index());
        let tail = self.open_tail();
        if at > 0 {
            let prev = &mut self.entries[at - 1].body;
            if prev.last().is_some_and(|l| !l.is_blank()) {
                prev.push(Line::Raw(String::new()));
            }
        }
        self.entries.splice(at..at, new);
        self.close_tail(tail);

        if let Some(d) = default.filter(|&d| d >= at) {
            self.set_default_index(d + n);
        }
    }

    /// Separators live at the end of each entry's body, but the last entry
    /// usually has none. Give it one while entries are rearranged; returns
    /// how many blank lines the file originally ended with.
    fn open_tail(&mut self) -> usize {
        let last = self.entries.last_mut().expect("entries");
        let blanks = last.body.iter().rev().take_while(|l| l.is_blank()).count();
        if blanks == 0 {
            last.body.push(Line::Raw(String::new()));
        }
        blanks
    }

    /// Give whichever entry is now last the file's original ending.
    fn close_tail(&mut self, blanks: usize) {
        let last = self.entries.last_mut().expect("entries");
        while last.body.last().is_some_and(Line::is_blank) {
            last.body.pop();
        }
        last.body.extend((0..blanks).map(|_| Line::Raw(String::new())));
    }

    /// Remove the entry at `index` (and anything nested under it), keeping
    /// default_entry pointing at the same entry where possible.
    pub fn remove_entry(&mut self, index: usize) {
        let end = self.block_end(index);
        let default = self.get("default_entry").and(self.default_index());
        self.entries.drain(index..end);

        if let Some(d) = default {
            if d >= end {
                self.set_default_index(d - (end - index));
            } else if d >= index {
                self.remove("default_entry"); // the default itself was removed
            }
        }
    }

    /// One past the last entry nested under `index`.
    pub fn block_end(&self, index: usize) -> usize {
        let depth = self.entries[index].depth;
        let mut end = index + 1;
        while end < self.entries.len() && self.entries[end].depth > depth {
            end += 1;
        }
        end
    }

    /// The directory an entry sits in, if any.
    fn parent(&self, index: usize) -> Option<usize> {
        let depth = self.entries[index].depth;
        (0..index).rev().find(|&i| self.entries[i].depth < depth)
    }

    /// Entries can be reordered among their siblings: same depth, same directory.
    pub fn can_move(&self, from: usize, target: usize) -> bool {
        from != target
            && from < self.entries.len()
            && target < self.entries.len()
            && self.entries[from].depth == self.entries[target].depth
            && self.parent(from) == self.parent(target)
    }

    /// Move the entry at `from` (with anything nested under it) to just
    /// before or after its sibling `target`. Keeps default_entry on the
    /// same entry and keeps blank-line separators tidy. Returns whether
    /// anything moved.
    pub fn move_entry(&mut self, from: usize, target: usize, after: bool) -> bool {
        if !self.can_move(from, target) {
            return false;
        }
        let from_end = self.block_end(from);
        let mut at = if after { self.block_end(target) } else { target };
        if (from..=from_end).contains(&at) {
            return false; // already there
        }

        let tail = self.open_tail();

        let default = self.get("default_entry").and(self.default_index());
        let mut order: Vec<usize> = (0..self.entries.len()).collect();

        let block: Vec<Entry> = self.entries.drain(from..from_end).collect();
        let ids: Vec<usize> = order.drain(from..from_end).collect();
        if at > from {
            at -= from_end - from;
        }
        self.entries.splice(at..at, block);
        order.splice(at..at, ids);

        self.close_tail(tail);

        if let Some(d) = default {
            let new_pos = order.iter().position(|&i| i == d).expect("entry kept");
            if new_pos != d {
                self.set_default_index(new_pos);
            }
        }
        true
    }

    // ---- default entry -------------------------------------------------
    // default_entry is a 1-based index into the menu.
    // TODO: verify how Limine counts entries nested inside directories;
    // this currently counts every header in file order.

    /// 0-based index into `entries` of the default entry, if any.
    pub fn default_index(&self) -> Option<usize> {
        match self.get("default_entry") {
            None => (!self.entries.is_empty()).then_some(0),
            Some(v) => {
                let n: usize = v.trim().parse().ok()?;
                (1..=self.entries.len()).contains(&n).then(|| n - 1)
            }
        }
    }

    pub fn set_default_index(&mut self, i: usize) {
        self.set("default_entry", &(i + 1).to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub const SAMPLE: &str = "\
timeout: 5
# a comment
${ROOT}=root=PARTUUID=abcd

/Arch Linux (linux)
    protocol: linux
    path: boot():/vmlinuz-linux
    cmdline: ${ROOT} rw
    module_path: boot():/initramfs-linux.img

/+Tools
//Memtest
    protocol: efi
    path: boot():/memtest.efi

/Windows
    protocol: efi
    path: guid(572231d9-a1a6-4a91-9c1b-4f2cb18df324):/EFI/Microsoft/Boot/bootmgfw.efi
";

    fn sample() -> LimineConfig {
        LimineConfig::parse(SAMPLE)
    }

    /// Run with `cargo test -- --ignored`: checks the config on this machine.
    #[test]
    #[ignore]
    fn round_trip_real_config() {
        let path = find_config().expect("no limine.conf on this machine");
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(LimineConfig::parse(&text).render(), text);
    }

    #[test]
    fn round_trip_is_exact() {
        assert_eq!(sample().render(), SAMPLE);
    }

    #[test]
    fn round_trip_without_trailing_newline() {
        let text = SAMPLE.trim_end_matches('\n');
        assert_eq!(LimineConfig::parse(text).render(), text);
    }

    #[test]
    fn globals() {
        let cfg = sample();
        assert_eq!(cfg.get("timeout"), Some("5"));
        assert_eq!(cfg.get("TIMEOUT"), Some("5"));
        assert_eq!(cfg.get("default_entry"), None);
    }

    #[test]
    fn entries() {
        let cfg = sample();
        let names: Vec<_> = cfg.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Arch Linux (linux)", "Tools", "Memtest", "Windows"]);
        assert!(cfg.entries[1].expanded);
        assert!(cfg.entries[1].is_directory());
        assert_eq!(cfg.entries[2].depth, 2);
        assert_eq!(cfg.entries[0].get("path"), Some("boot():/vmlinuz-linux"));
        // Values containing colons are kept whole.
        assert!(cfg.entries[3].get("path").unwrap().starts_with("guid(572231d9"));
    }

    #[test]
    fn set_existing_global_only_changes_that_line() {
        let mut cfg = sample();
        cfg.set("timeout", "10");
        assert_eq!(cfg.render(), SAMPLE.replace("timeout: 5", "timeout: 10"));
    }

    #[test]
    fn add_global_goes_after_last_option() {
        let mut cfg = sample();
        cfg.set_default_index(3);
        let out = cfg.render();
        assert!(out.starts_with("timeout: 5\ndefault_entry: 4\n"));
        assert_eq!(LimineConfig::parse(&out).default_index(), Some(3));
    }

    #[test]
    fn default_index_defaults_to_first() {
        assert_eq!(sample().default_index(), Some(0));
    }

    #[test]
    fn rename_entry_keeps_expanded_marker() {
        let mut cfg = sample();
        cfg.entries[1].rename("Utilities");
        assert!(cfg.render().contains("/+Utilities\n"));
    }

    #[test]
    fn edit_entry_option_keeps_indent() {
        let mut cfg = sample();
        cfg.entries[0].set("cmdline", "${ROOT} rw quiet");
        assert!(cfg.render().contains("    cmdline: ${ROOT} rw quiet\n"));
    }

    #[test]
    fn add_entry_option() {
        let mut cfg = sample();
        cfg.entries[3].set("comment", "Dual boot");
        assert_eq!(cfg.render().lines().last(), Some("    comment: Dual boot"));
    }

    #[test]
    fn remove_directory_removes_children_and_shifts_default() {
        let mut cfg = sample();
        cfg.set_default_index(3); // Windows
        cfg.remove_entry(1); // Tools + Memtest
        let names: Vec<_> = cfg.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Arch Linux (linux)", "Windows"]);
        assert_eq!(cfg.get("default_entry"), Some("2"));
    }

    #[test]
    fn removing_default_clears_it() {
        let mut cfg = sample();
        cfg.set_default_index(3);
        cfg.remove_entry(3);
        assert_eq!(cfg.get("default_entry"), None);
    }

    #[test]
    fn removing_after_default_keeps_it() {
        let mut cfg = sample();
        cfg.set_default_index(0);
        cfg.remove_entry(3);
        assert_eq!(cfg.get("default_entry"), Some("1"));
    }

    fn names(cfg: &LimineConfig) -> Vec<&str> {
        cfg.entries.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn move_last_entry_to_top_keeps_file_tidy() {
        let mut cfg = sample();
        assert!(cfg.move_entry(3, 0, false));
        assert_eq!(names(&cfg), ["Windows", "Arch Linux (linux)", "Tools", "Memtest"]);
        let out = cfg.render();
        assert!(out.contains("bootmgfw.efi\n\n/Arch Linux (linux)\n"));
        assert!(out.ends_with("    path: boot():/memtest.efi\n"));
        // Moving it back restores the original file exactly.
        assert!(cfg.move_entry(0, 2, true)); // after Tools (and its Memtest)
        assert_eq!(cfg.render(), SAMPLE);
    }

    #[test]
    fn move_directory_takes_children() {
        let mut cfg = sample();
        assert!(cfg.move_entry(1, 0, false));
        assert_eq!(names(&cfg), ["Tools", "Memtest", "Arch Linux (linux)", "Windows"]);
    }

    #[test]
    fn move_keeps_default_on_same_entry() {
        let mut cfg = sample();
        cfg.set_default_index(3); // Windows
        cfg.move_entry(3, 0, false);
        assert_eq!(cfg.get("default_entry"), Some("1"));
        cfg.move_entry(1, 2, true); // Arch after Tools; Windows stays first
        assert_eq!(cfg.get("default_entry"), Some("1"));
        assert_eq!(names(&cfg), ["Windows", "Tools", "Memtest", "Arch Linux (linux)"]);
    }

    #[test]
    fn move_only_among_siblings() {
        let mut cfg = sample();
        assert!(!cfg.can_move(2, 0)); // Memtest is inside Tools
        assert!(!cfg.can_move(0, 2));
        assert!(!cfg.move_entry(0, 0, true));
        assert!(!cfg.move_entry(0, 1, false)); // already directly above Tools
        assert_eq!(cfg.render(), SAMPLE);
    }

    #[test]
    fn add_entry_separates_with_blank_line() {
        let mut cfg = sample();
        cfg.add_entry(Entry::new("New", vec![Line::Opt(Opt::new("protocol", "efi", "    "))]));
        assert!(cfg.render().ends_with("bootmgfw.efi\n\n/New\n    protocol: efi\n"));
    }
}
