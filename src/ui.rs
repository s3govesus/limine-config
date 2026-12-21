//! GTK4 / libadwaita user interface.

use std::cell::{Cell, RefCell};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

use crate::config::{self, Entry, LimineConfig};
use crate::detect::{self, Candidate, Protocol};
use crate::recovery::{self, Availability, Kind};
use crate::writer;

/// Everything the main window needs; shared by the signal handlers.
pub struct Window {
    pub window: adw::ApplicationWindow,
    path: RefCell<Option<PathBuf>>,
    /// Where to look for the config as root, if we can't read it ourselves.
    locked: RefCell<Vec<PathBuf>>,
    unlocking: Cell<bool>,
    config: RefCell<Option<LimineConfig>>,
    dirty: Cell<bool>,
    toasts: adw::ToastOverlay,
    title: adw::WindowTitle,
    save_button: gtk::Button,
    add_menu: gtk::MenuButton,
    page_holder: adw::Bin,
}

fn toast(overlay: &adw::ToastOverlay, msg: &str, timeout: u32) {
    let t = adw::Toast::new(msg);
    t.set_timeout(timeout);
    overlay.add_toast(t);
}

impl Window {
    pub fn new(app: &adw::Application, path: Option<PathBuf>) -> Rc<Self> {
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("Limine Configuration")
            .default_width(720)
            .default_height(760)
            .build();

        let title = adw::WindowTitle::new("Limine Configuration", "");
        let header = adw::HeaderBar::new();
        header.set_title_widget(Some(&title));

        let save_button = gtk::Button::with_label("Save");
        save_button.add_css_class("suggested-action");
        header.pack_end(&save_button);

        let reload_button = gtk::Button::builder()
            .icon_name("view-refresh-symbolic")
            .tooltip_text("Reload from disk")
            .build();
        header.pack_start(&reload_button);

        let menu = gio::Menu::new();
        menu.append(Some("Find Operating Systems…"), Some("win.find-os"));
        menu.append(Some("Recovery Entries…"), Some("win.recovery"));
        let add_menu = gtk::MenuButton::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text("Add entries")
            .menu_model(&menu)
            .build();
        header.pack_start(&add_menu);

        let page_holder = adw::Bin::new();
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&page_holder));
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&toolbar));
        window.set_content(Some(&toasts));

        let this = Rc::new(Window {
            window,
            path: RefCell::new(path),
            locked: RefCell::new(vec![]),
            unlocking: Cell::new(false),
            config: RefCell::new(None),
            dirty: Cell::new(false),
            toasts,
            title,
            save_button: save_button.clone(),
            add_menu,
            page_holder,
        });

        let w = this.clone();
        save_button.connect_clicked(move |_| w.save());
        let w = this.clone();
        reload_button.connect_clicked(move |_| {
            w.load();
            w.unlock_if_needed();
        });
        let find = gio::SimpleAction::new("find-os", None);
        let w = this.clone();
        find.connect_activate(move |_, _| discover_dialog(&w));
        this.window.add_action(&find);
        let rec = gio::SimpleAction::new("recovery", None);
        let w = this.clone();
        rec.connect_activate(move |_, _| recovery_dialog(&w));
        this.window.add_action(&rec);

        this.load();
        this
    }

    // ---- state ---------------------------------------------------------

    fn set_dirty(&self, dirty: bool) {
        self.dirty.set(dirty);
        self.save_button.set_sensitive(dirty);
        let subtitle = match &*self.path.borrow() {
            Some(p) => format!("{}{}", p.display(), if dirty { " •" } else { "" }),
            None => String::new(),
        };
        self.title.set_subtitle(&subtitle);
    }

    fn show_status(&self, icon: &str, title: &str, description: &str) {
        let page = adw::StatusPage::builder().icon_name(icon).title(title).description(description).build();
        self.page_holder.set_child(Some(&page));
        self.save_button.set_sensitive(false);
        self.add_menu.set_sensitive(false);
    }

    fn load(self: &Rc<Self>) {
        self.locked.borrow_mut().clear();
        let path = self.path.borrow().clone();
        let Some(path) = path else {
            match config::hidden_candidates() {
                hidden if hidden.is_empty() => self.show_not_found(),
                hidden => self.show_locked(hidden, "Your password is needed to look for limine.conf."),
            }
            return;
        };
        match LimineConfig::load(&path) {
            Ok(cfg) => self.show_config(cfg),
            Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                let why = format!("Your password is needed to read {}.", path.display());
                self.show_locked(vec![path], &why);
            }
            Err(e) => self.show_status("dialog-error-symbolic", "Could not read config", &e.to_string()),
        }
    }

    fn show_config(self: &Rc<Self>, cfg: LimineConfig) {
        *self.config.borrow_mut() = Some(cfg);
        self.add_menu.set_sensitive(true);
        self.page_holder.set_child(Some(&self.build_page()));
        self.set_dirty(false);
    }

    fn show_not_found(&self) {
        self.show_status(
            "dialog-warning-symbolic",
            "No limine.conf found",
            "Pass the path on the command line: limine-config /path/to/limine.conf",
        );
    }

    /// Say that only root can read the config, with a button to try that.
    fn show_locked(self: &Rc<Self>, paths: Vec<PathBuf>, description: &str) {
        *self.locked.borrow_mut() = paths;
        self.show_status("dialog-password-symbolic", "Administrator Access Needed", description);
        let button = gtk::Button::builder().label("Unlock…").halign(gtk::Align::Center).build();
        button.add_css_class("pill");
        button.add_css_class("suggested-action");
        let w = self.clone();
        button.connect_clicked(move |_| w.unlock_if_needed());
        if let Some(page) = self.page_holder.child().and_downcast::<adw::StatusPage>() {
            page.set_child(Some(&button));
        }
    }

    /// If the config is only readable by root, ask for a password and read it.
    pub fn unlock_if_needed(self: &Rc<Self>) {
        let paths = self.locked.borrow().clone();
        if paths.is_empty() || self.unlocking.replace(true) {
            return;
        }
        let w = self.clone();
        glib::spawn_future_local(async move {
            // pkexec blocks until the password prompt is answered.
            let result = gio::spawn_blocking(move || writer::read_as_root(&paths)).await;
            w.unlocking.set(false);
            match result.unwrap_or_else(|_| Err("Reading the config failed unexpectedly.".into())) {
                Ok(Some((path, text))) => {
                    w.locked.borrow_mut().clear();
                    *w.path.borrow_mut() = Some(path);
                    w.show_config(LimineConfig::parse(&text));
                }
                Ok(None) => {
                    w.locked.borrow_mut().clear();
                    w.show_not_found();
                }
                // Keep the Unlock button so it can be tried again.
                Err(e) => toast(&w.toasts, &format!("Could not read config: {e}"), 6),
            }
        });
    }

    /// Redraw after a structural change (entries added or removed).
    fn rebuild(self: &Rc<Self>) {
        self.page_holder.set_child(Some(&self.build_page()));
        self.set_dirty(true);
    }

    fn save(&self) {
        let (Some(path), Some(cfg)) = (&*self.path.borrow(), &*self.config.borrow()) else { return };
        match writer::save(path, &cfg.render()) {
            Ok(backup) => {
                self.set_dirty(false);
                let name = backup.file_name().unwrap_or_default().to_string_lossy();
                toast(&self.toasts, &format!("Saved. Previous version backed up to {name}"), 5);
            }
            Err(e) => toast(&self.toasts, &format!("Save failed: {e}"), 6),
        }
    }

    /// Run `f` on the loaded config and mark the window dirty.
    fn edit(&self, f: impl FnOnce(&mut LimineConfig)) {
        if let Some(cfg) = self.config.borrow_mut().as_mut() {
            f(cfg);
        }
        self.set_dirty(true);
    }

    // ---- page ----------------------------------------------------------

    fn build_page(self: &Rc<Self>) -> adw::PreferencesPage {
        let cfg_ref = self.config.borrow();
        let cfg = cfg_ref.as_ref().expect("config loaded");
        let page = adw::PreferencesPage::new();

        let general = adw::PreferencesGroup::builder().title("General").build();
        page.add(&general);

        // Timeout
        let timeout_row = adw::SpinRow::with_range(0.0, 600.0, 1.0);
        timeout_row.set_title("Timeout");
        timeout_row.set_subtitle("Seconds before the default entry boots");
        if let Some(t) = cfg.get("timeout").and_then(|t| t.trim().parse::<f64>().ok()) {
            timeout_row.set_value(t);
        } else if cfg.get("timeout").is_none() {
            timeout_row.set_value(5.0); // Limine's default
        }
        let w = self.clone();
        timeout_row.connect_notify_local(Some("value"), move |row, _| {
            w.edit(|cfg| cfg.set("timeout", &(row.value() as i64).to_string()));
        });
        general.add(&timeout_row);

        // Default entry: only bootable entries, not directories.
        let choices: Vec<usize> = (0..cfg.entries.len()).filter(|&i| !cfg.entries[i].is_directory()).collect();
        let names: Vec<&str> = choices.iter().map(|&i| cfg.entries[i].name.as_str()).collect();
        let default_row = adw::ComboRow::builder().title("Default entry").model(&gtk::StringList::new(&names)).build();
        if let Some(pos) = cfg.default_index().and_then(|d| choices.iter().position(|&c| c == d)) {
            default_row.set_selected(pos as u32);
        }
        let w = self.clone();
        default_row.connect_notify_local(Some("selected"), move |row, _| {
            if let Some(&i) = choices.get(row.selected() as usize) {
                w.edit(|cfg| cfg.set_default_index(i));
            }
        });
        general.add(&default_row);

        // Entries
        let entries_group = adw::PreferencesGroup::builder()
            .title("Boot entries")
            .description("Drag entries to change their order in the boot menu.")
            .build();
        page.add(&entries_group);
        for (i, entry) in cfg.entries.iter().enumerate() {
            entries_group.add(&self.build_entry_row(i, entry));
        }
        page
    }

    fn build_entry_row(self: &Rc<Self>, index: usize, entry: &Entry) -> adw::ExpanderRow {
        let row = adw::ExpanderRow::builder().title(&entry.name).use_markup(false).build();
        if entry.depth > 1 {
            row.set_margin_start(24 * (entry.depth as i32 - 1));
        }
        row.set_subtitle(&if entry.is_directory() {
            "Directory".to_string()
        } else {
            format!("{} · {}", entry.get("protocol").unwrap_or_default(), entry.get("path").unwrap_or_default())
        });

        let handle = gtk::Image::from_icon_name("list-drag-handle-symbolic");
        handle.add_css_class("dim-label");
        row.add_prefix(&handle);
        self.add_drag_and_drop(&row, index);

        let remove = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text("Remove entry")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        let w = self.clone();
        let name = entry.name.clone();
        remove.connect_clicked(move |_| {
            if let Some(cfg) = w.config.borrow_mut().as_mut() {
                cfg.remove_entry(index);
            }
            // Rebuild outside this handler: it destroys the button being clicked.
            let w = w.clone();
            let name = name.clone();
            glib::idle_add_local_once(move || {
                w.rebuild();
                toast(&w.toasts, &format!("Removed “{name}”"), 5);
            });
        });
        row.add_suffix(&remove);

        let name_row = adw::EntryRow::builder().title("Name").text(&entry.name).build();
        let w = self.clone();
        let expander = row.clone();
        name_row.connect_changed(move |e| {
            let text = e.text();
            expander.set_title(&text);
            w.edit(|cfg| cfg.entries[index].rename(&text));
        });
        row.add_row(&name_row);

        for (line, opt) in entry.options() {
            let opt_row = adw::EntryRow::builder().title(&opt.key).text(&opt.value).build();
            let w = self.clone();
            opt_row.connect_changed(move |e| {
                let text = e.text();
                w.edit(|cfg| cfg.entries[index].set_option_at(line, &text));
            });
            row.add_row(&opt_row);
        }
        row
    }

    /// Let `row` (the entry at `index`) be dragged, and accept drops of
    /// its siblings onto it: above it on the top half, below it on the bottom.
    fn add_drag_and_drop(self: &Rc<Self>, row: &adw::ExpanderRow, index: usize) {
        let source = gtk::DragSource::builder().actions(gdk::DragAction::MOVE).build();
        let hotspot = Rc::new(Cell::new((0, 0)));
        let (r, hs) = (row.clone(), hotspot.clone());
        source.connect_prepare(move |_, x, y| {
            // Leave drags inside the text fields to the text fields.
            let picked = r.pick(x, y, gtk::PickFlags::DEFAULT);
            if picked.is_some_and(|w| w.ancestor(adw::EntryRow::static_type()).is_some()) {
                return None;
            }
            hs.set((x as i32, y as i32));
            Some(gdk::ContentProvider::for_value(&(index as u32).to_value()))
        });
        let r = row.clone();
        source.connect_drag_begin(move |src, _| {
            let (x, y) = hotspot.get();
            src.set_icon(Some(&gtk::WidgetPaintable::new(Some(&r))), x, y);
            r.add_css_class("dragging");
        });
        let r = row.clone();
        source.connect_drag_end(move |_, _, _| r.remove_css_class("dragging"));
        row.add_controller(source);

        let target = gtk::DropTarget::new(u32::static_type(), gdk::DragAction::MOVE);
        target.set_preload(true); // so motion can check the dragged entry
        let clear = |r: &adw::ExpanderRow| {
            r.remove_css_class("drop-above");
            r.remove_css_class("drop-below");
        };
        let (w, r) = (self.clone(), row.clone());
        target.connect_motion(move |t, _, y| {
            clear(&r);
            let from = t.value().and_then(|v| v.get::<u32>().ok());
            let allowed = from.is_some_and(|f| {
                w.config.borrow().as_ref().is_some_and(|c| c.can_move(f as usize, index))
            });
            if !allowed {
                return gdk::DragAction::empty();
            }
            r.add_css_class(if y < r.height() as f64 / 2.0 { "drop-above" } else { "drop-below" });
            gdk::DragAction::MOVE
        });
        let r = row.clone();
        target.connect_leave(move |_| clear(&r));
        let (w, r) = (self.clone(), row.clone());
        target.connect_drop(move |_, value, _, y| {
            clear(&r);
            let Ok(from) = value.get::<u32>() else { return false };
            let after = y >= r.height() as f64 / 2.0;
            let moved = w.config.borrow_mut().as_mut().is_some_and(|c| c.move_entry(from as usize, index, after));
            if moved {
                // Rebuild outside this handler: it destroys the rows involved.
                let w = w.clone();
                glib::idle_add_local_once(move || w.rebuild());
            }
            moved
        });
        row.add_controller(target);
    }

    fn add_recovery(self: &Rc<Self>, entries: Vec<Entry>, submenu: bool) {
        let n = match self.config.borrow_mut().as_mut() {
            Some(cfg) => recovery::add_to_config(cfg, entries, submenu),
            None => return,
        };
        if n == 0 {
            toast(&self.toasts, "Those entries are already in the boot menu", 5);
            return;
        }
        self.rebuild();
        let msg = format!("Added {n} recovery entr{}", if n == 1 { "y" } else { "ies" });
        toast(&self.toasts, &msg, 5);
    }

    fn add_candidates(self: &Rc<Self>, chosen: Vec<Candidate>) {
        let needs_cmdline = chosen.iter().any(|c| c.protocol == Protocol::Linux && c.cmdline.as_deref() == Some(""));
        let n = chosen.len();
        if let Some(cfg) = self.config.borrow_mut().as_mut() {
            for c in &chosen {
                cfg.add_entry(c.to_entry());
            }
        }
        self.rebuild();
        let mut msg = format!("Added {n} entr{}", if n == 1 { "y" } else { "ies" });
        if needs_cmdline {
            msg.push_str(". Fill in the kernel command line before saving");
        }
        toast(&self.toasts, &msg, 6);
    }
}

// --------------------------------------------------------------------------
// "Find Operating Systems" dialog

enum Msg {
    Log(String),
    Done(Result<Vec<Candidate>, String>),
}

fn pill_button(label: &str) -> gtk::Button {
    gtk::Button::builder()
        .label(label)
        .halign(gtk::Align::Center)
        .css_classes(["suggested-action", "pill"])
        .build()
}

fn discover_dialog(win: &Rc<Window>) {
    let dialog = adw::Dialog::builder()
        .title("Find Operating Systems")
        .content_width(560)
        .content_height(560)
        .build();

    let stack = gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).build();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&stack));

    let add_button = pill_button("Add Selected");
    add_button.set_sensitive(false);
    add_button.set_margin_top(12);
    add_button.set_margin_bottom(12);
    let bottom = gtk::CenterBox::builder().center_widget(&add_button).visible(false).build();
    toolbar.add_bottom_bar(&bottom);
    dialog.set_child(Some(&toolbar));

    // Start page
    let start = adw::PreferencesPage::new();
    let group = adw::PreferencesGroup::builder()
        .description(
            "Looks at the firmware's boot entries and the EFI system partitions on every disk for \
             Windows, other Linux distributions and other bootloaders.",
        )
        .build();
    let mount_row = adw::SwitchRow::builder()
        .title("Scan unmounted partitions")
        .subtitle("Mounts them read-only for the scan. May ask for your password.")
        .active(true)
        .build();
    group.add(&mount_row);
    start.add(&group);
    let search = pill_button("Search");
    search.set_margin_top(12);
    let button_group = adw::PreferencesGroup::new();
    button_group.add(&search);
    start.add(&button_group);
    stack.add_named(&start, Some("start"));

    let checks: Rc<RefCell<Vec<(gtk::CheckButton, Candidate)>>> = Rc::default();

    let update_add = {
        let checks = checks.clone();
        let add_button = add_button.clone();
        move || add_button.set_sensitive(checks.borrow().iter().any(|(c, _)| c.is_active()))
    };

    {
        let (win, stack, checks, bottom, update_add) =
            (win.clone(), stack.clone(), checks.clone(), bottom.clone(), Rc::new(update_add.clone()));
        search.connect_clicked(move |_| {
            let busy = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(12)
                .valign(gtk::Align::Center)
                .halign(gtk::Align::Center)
                .build();
            let spinner = adw::Spinner::new();
            spinner.set_size_request(32, 32);
            busy.append(&spinner);
            let status = gtk::Label::builder().label("Searching…").css_classes(["dim-label"]).build();
            busy.append(&status);
            stack.add_named(&busy, Some("busy"));
            stack.set_visible_child_name("busy");

            let cfg = win.config.borrow().clone().expect("config loaded");
            let path = win.path.borrow().clone();
            let mount = mount_row.is_active();
            let (tx, rx) = async_channel::unbounded::<Msg>();
            std::thread::spawn(move || {
                let log_tx = tx.clone();
                let log = move |m: String| {
                    let _ = log_tx.send_blocking(Msg::Log(m));
                };
                let result = detect::discover(&cfg, path.as_deref(), mount, &log);
                let _ = tx.send_blocking(Msg::Done(result));
            });

            let (stack, checks, bottom, update_add) = (stack.clone(), checks.clone(), bottom.clone(), update_add.clone());
            glib::spawn_future_local(async move {
                while let Ok(msg) = rx.recv().await {
                    match msg {
                        Msg::Log(m) => status.set_label(&format!("{m}…")),
                        Msg::Done(result) => {
                            let page = results_page(result, &checks, update_add.clone());
                            bottom.set_visible(!checks.borrow().is_empty());
                            update_add();
                            stack.add_named(&page, Some("results"));
                            stack.set_visible_child_name("results");
                            break;
                        }
                    }
                }
            });
        });
    }

    {
        let (win, dialog_ref) = (win.clone(), dialog.clone());
        add_button.connect_clicked(move |_| {
            let chosen: Vec<Candidate> =
                checks.borrow().iter().filter(|(c, _)| c.is_active()).map(|(_, cand)| cand.clone()).collect();
            win.add_candidates(chosen);
            dialog_ref.close();
        });
    }

    dialog.present(Some(&win.window));
}

fn results_page(
    result: Result<Vec<Candidate>, String>,
    checks: &Rc<RefCell<Vec<(gtk::CheckButton, Candidate)>>>,
    on_toggle: Rc<impl Fn() + 'static>,
) -> gtk::Widget {
    let found = match result {
        Err(e) => {
            return adw::StatusPage::builder()
                .icon_name("dialog-error-symbolic")
                .title("Search failed")
                .description(e)
                .build()
                .upcast();
        }
        Ok(f) if f.is_empty() => {
            return adw::StatusPage::builder()
                .icon_name("system-search-symbolic")
                .title("Nothing found")
                .description("No bootable operating systems were found.")
                .build()
                .upcast();
        }
        Ok(f) => f,
    };

    let page = adw::PreferencesPage::new();
    let new = adw::PreferencesGroup::builder().title("Found").build();
    let existing = adw::PreferencesGroup::builder().title("Already in the boot menu").build();

    for cand in found.iter().cloned() {
        let row = adw::ActionRow::builder().title(&cand.name).use_markup(false).build();
        let device = cand.partition.as_ref().map_or("unknown partition", |p| p.device.as_str());
        let mut subtitle = format!(
            "{}\n{device} · found via {}",
            cand.limine_path.as_deref().unwrap_or(&cand.file),
            cand.source
        );
        if let Some(note) = &cand.note {
            subtitle.push('\n');
            subtitle.push_str(note);
        }
        row.set_subtitle(&subtitle);

        if cand.already_configured {
            row.add_prefix(&gtk::Image::from_icon_name("object-select-symbolic"));
            existing.add(&row);
            continue;
        }
        let usable = cand.limine_path.is_some();
        let check = gtk::CheckButton::builder()
            .valign(gtk::Align::Center)
            .sensitive(usable)
            .active(usable && cand.protocol == Protocol::Efi)
            .build();
        let on_toggle = on_toggle.clone();
        check.connect_toggled(move |_| on_toggle());
        row.add_prefix(&check);
        row.set_activatable_widget(Some(&check));
        checks.borrow_mut().push((check, cand));
        new.add(&row);
    }

    if checks.borrow().is_empty() {
        page.add(
            &adw::PreferencesGroup::builder()
                .title("Nothing new")
                .description("Every operating system found is already in the boot menu.")
                .build(),
        );
    } else {
        page.add(&new);
    }
    if found.iter().any(|c| c.already_configured) {
        page.add(&existing);
    }
    page.upcast()
}

// --------------------------------------------------------------------------
// "Add Recovery Entries" dialog

fn check_row(title: &str, subtitle: &str) -> (adw::ActionRow, gtk::CheckButton) {
    let row = adw::ActionRow::builder().title(title).subtitle(subtitle).use_markup(false).build();
    let check = gtk::CheckButton::builder().valign(gtk::Align::Center).build();
    row.add_prefix(&check);
    row.set_activatable_widget(Some(&check));
    (row, check)
}

fn recovery_dialog(win: &Rc<Window>) {
    let Some(cfg) = win.config.borrow().clone() else { return };
    let bases = recovery::linux_entries(&cfg);
    let boot_root = win.path.borrow().as_deref().and_then(recovery::boot_root);

    let dialog = adw::Dialog::builder()
        .title("Add Recovery Entries")
        .content_width(600)
        .content_height(680)
        .build();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    dialog.set_child(Some(&toolbar));

    if bases.is_empty() {
        toolbar.set_content(Some(
            &adw::StatusPage::builder()
                .icon_name("dialog-information-symbolic")
                .title("No Linux entries")
                .description("Recovery entries are made from an existing Linux entry. Add one first.")
                .build(),
        ));
        dialog.present(Some(&win.window));
        return;
    }

    let page = adw::PreferencesPage::new();
    toolbar.set_content(Some(&page));

    // Which kernel to base them on; start with the default entry if it's Linux.
    let names: Vec<&str> = bases.iter().map(|&i| cfg.entries[i].name.as_str()).collect();
    let kernel_row = adw::ComboRow::builder().title("Based on").model(&gtk::StringList::new(&names)).build();
    if let Some(pos) = cfg.default_index().and_then(|d| bases.iter().position(|&b| b == d)) {
        kernel_row.set_selected(pos as u32);
    }
    let kernel_group = adw::PreferencesGroup::builder()
        .description("Copies this entry's kernel, initramfs and command line, then changes what it boots into.")
        .build();
    kernel_group.add(&kernel_row);
    page.add(&kernel_group);

    // One row per recovery kind.
    let kinds_group = adw::PreferencesGroup::builder().title("Entries to add").build();
    let mut kind_rows = vec![];
    for kind in Kind::ALL {
        let (row, check) = check_row(kind.title(), kind.description());
        kinds_group.add(&row);
        kind_rows.push((kind, row, check));
    }
    let memtest = boot_root.as_deref().and_then(recovery::find_memtest);
    let (memtest_row, memtest_check) = check_row(
        "Memory test (Memtest86+)",
        if memtest.is_some() {
            "Checks your RAM for faults. Doesn't depend on the kernel chosen above"
        } else {
            "Not installed. Install it with: sudo pacman -S memtest86+-efi"
        },
    );
    memtest_check.set_sensitive(memtest.is_some());
    memtest_check.set_active(memtest.is_some());
    kinds_group.add(&memtest_row);
    page.add(&kinds_group);

    let submenu_row = adw::SwitchRow::builder()
        .title("Group in a “Recovery” submenu")
        .subtitle("Keeps the main menu short. Uses the existing submenu if there is one.")
        .active(true)
        .build();
    let options_group = adw::PreferencesGroup::new();
    options_group.add(&submenu_row);
    page.add(&options_group);

    let add_button = pill_button("Add");
    add_button.set_margin_top(12);
    add_button.set_margin_bottom(12);
    toolbar.add_bottom_bar(&gtk::CenterBox::builder().center_widget(&add_button).build());

    let kind_rows = Rc::new(kind_rows);
    let checks: Vec<gtk::CheckButton> =
        kind_rows.iter().map(|(_, _, c)| c.clone()).chain([memtest_check.clone()]).collect();
    let update_add = {
        let add_button = add_button.clone();
        move || add_button.set_sensitive(checks.iter().any(|c| c.is_active()))
    };
    for c in kind_rows.iter().map(|(_, _, c)| c).chain([&memtest_check]) {
        let update_add = update_add.clone();
        c.connect_toggled(move |_| update_add());
    }

    let secure_boot = recovery::secure_boot_enabled();
    // Some kinds depend on the chosen kernel (the fallback image must exist).
    let refresh = {
        let (cfg, bases, kind_rows, kernel_row, update_add) =
            (cfg.clone(), bases.clone(), kind_rows.clone(), kernel_row.clone(), update_add.clone());
        move |initial: bool| {
            let base = &cfg.entries[bases[kernel_row.selected() as usize]];
            for (kind, row, check) in kind_rows.iter() {
                let availability = recovery::availability(base, *kind, boot_root.as_deref(), secure_boot);
                let (subtitle, usable) = match &availability {
                    Availability::Available => (kind.description(), true),
                    Availability::Unverified(note) => (note.as_str(), true),
                    Availability::Unavailable(reason) => (reason.as_str(), false),
                };
                row.set_subtitle(subtitle);
                check.set_sensitive(usable);
                if !usable {
                    check.set_active(false);
                } else if initial {
                    check.set_active(kind.default_on() && availability == Availability::Available);
                }
            }
            update_add();
        }
    };
    refresh(true);
    kernel_row.connect_notify_local(Some("selected"), move |_, _| refresh(false));

    let (w, dialog_ref) = (win.clone(), dialog.clone());
    add_button.connect_clicked(move |_| {
        let submenu = submenu_row.is_active();
        let depth = if submenu { 2 } else { 1 };
        let base = &cfg.entries[bases[kernel_row.selected() as usize]];
        let mut entries: Vec<Entry> = kind_rows
            .iter()
            .filter(|(_, _, c)| c.is_active())
            .map(|(kind, _, _)| recovery::recovery_entry(base, *kind, depth))
            .collect();
        if let Some(file) = memtest.as_deref().filter(|_| memtest_check.is_active()) {
            entries.push(recovery::memtest_entry(file, depth));
        }
        w.add_recovery(entries, submenu);
        dialog_ref.close();
    });

    dialog.present(Some(&win.window));
}
