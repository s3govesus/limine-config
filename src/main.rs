mod config;
mod detect;
mod recovery;
mod ui;
mod writer;

use std::path::PathBuf;

use adw::prelude::*;
use gtk::glib;

const APP_ID: &str = "io.github.limine_config.LimineConfig";

fn main() -> glib::ExitCode {
    let mut args = std::env::args();
    let argv0 = args.next().unwrap_or_else(|| "limine-config".into());
    let mut rest: Vec<String> = args.collect();
    let detect_only = rest.first().is_some_and(|a| a == "--detect");
    if detect_only {
        rest.remove(0);
    }
    let path = rest.first().map(PathBuf::from).or_else(config::find_config);

    if detect_only {
        return print_detected(path);
    }
    // Builds the UI without showing it, then quits (used to check the UI builds).
    let smoke_test = std::env::var_os("LIMINE_CONFIG_SMOKE_TEST").is_some();

    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_startup(|_| load_css());
    app.connect_activate(move |app| {
        if let Some(win) = app.active_window() {
            win.present();
            return;
        }
        let win = ui::Window::new(app, path.clone());
        if smoke_test {
            let app = app.clone();
            glib::idle_add_local_once(move || app.quit());
        } else {
            win.window.present();
            win.unlock_if_needed();
        }
    });
    // The config path is handled above; don't let GApplication see it.
    app.run_with_args(&[argv0])
}

/// Drop indicators for reordering entries.
fn load_css() {
    let provider = gtk::CssProvider::new();
    provider.load_from_string(
        ".drop-above { box-shadow: inset 0 3px 0 0 @accent_color; }
         .drop-below { box-shadow: inset 0 -3px 0 0 @accent_color; }
         .dragging { opacity: 0.4; }",
    );
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
}

/// `limine-config --detect [path]`: print what the search finds, without
/// mounting anything.
fn print_detected(path: Option<PathBuf>) -> glib::ExitCode {
    let cfg = match path.as_deref().map(config::LimineConfig::load) {
        Some(Ok(cfg)) => cfg,
        Some(Err(e)) => {
            eprintln!("{}: {e}", path.unwrap().display());
            return glib::ExitCode::FAILURE;
        }
        None => config::LimineConfig::parse(""),
    };
    let log = |m: String| eprintln!("{m}");
    match detect::discover(&cfg, path.as_deref(), false, &log) {
        Ok(found) => {
            for c in found {
                let status = if c.already_configured { "in menu" } else { "new" };
                println!("[{status}] {} ({}, via {})", c.name, c.protocol.as_str(), c.source);
                println!("    {}", c.limine_path.as_deref().unwrap_or(&c.file));
                if let Some(note) = c.note {
                    println!("    note: {note}");
                }
            }
            glib::ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            glib::ExitCode::FAILURE
        }
    }
}
