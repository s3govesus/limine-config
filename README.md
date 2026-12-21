# limine-config

A native GTK4 / libadwaita GUI, written in Rust, for editing the [Limine](https://github.com/limine-bootloader/limine) bootloader's `limine.conf`.

## Features (so far)

- Finds `limine.conf` in the usual places (`/boot/limine/`, `/boot/`, `/boot/EFI/…`, `/efi/…`), or takes a path argument
- Edit the menu timeout and default entry
- Rename, edit and remove boot entries; drag to reorder them
- **Recovery entries** (+ menu): copies an existing Linux entry (including unified kernel images) into a collapsible "Recovery" submenu, with:
  - Rescue mode (`systemd.unit=rescue.target`), emergency shell (`systemd.unit=emergency.target`), and a root shell without systemd (`init=/bin/sh`). `quiet`/`splash` are dropped so you can see what's happening
  - Fallback initramfs (mkinitcpio's `-fallback` image), if it's been built
  - Memtest86+, if `memtest86+-efi` is installed
  - Each recovery entry gets a `comment:` describing it, and entries already in the menu aren't added twice
- **Find other operating systems** (+ menu) and add them to the menu:
  - Reads the firmware's UEFI boot entries (no root needed)
  - Scans every FAT/EFI system partition for Windows, other distros' shim/GRUB, systemd-boot, rEFInd and unified kernel images. Unmounted partitions are mounted read-only through udisks for the scan, which may ask for your password
  - Finds Linux kernels on FAT partitions that have no entry yet, reusing an existing entry's kernel command line where it can
  - Leaves out what's already in the menu, and Limine's own binaries
  - Adds entries that chainload the OS's EFI bootloader with `guid(PARTUUID):/…` paths. Limine 9+ reads only FAT/ISO9660, so kernels on ext4/btrfs can't be loaded directly; boot those distros through their own EFI loader
- Saves losslessly: lines you didn't touch, including comments, macros and spacing, are written back byte-for-byte
- Asks for your password (through `pkexec`) to read the config when `/boot` is only accessible to root
- Saves through `pkexec` when the file is root-owned, and keeps the previous version as `limine.conf.limine-config.bak`

## Requirements

Arch: `pacman -S --needed rust gtk4 libadwaita pkgconf`

Runtime only needs `gtk4`, `libadwaita`, `util-linux` (lsblk/findmnt), `udisks2` and `polkit`, which a GNOME desktop already has.

## Installing

```sh
./install.sh                         # builds, then installs to /usr/local (asks for sudo)
./install.sh --uninstall             # removes it
PREFIX=~/.local ./install.sh         # or install just for your user
```

This installs `limine-config` and a desktop entry, so it shows up in the app grid as "Limine Configuration".

## Building and running

```sh
cargo run                            # auto-detect config
cargo run -- ./test.conf             # edit a specific file
cargo run -- --detect                # print what "Find operating systems" finds (no mounting)
cargo build --release                # → target/release/limine-config
```

## Tests

```sh
cargo test                           # unit tests
cargo test -- --ignored              # also round-trip this machine's real limine.conf
LIMINE_CONFIG_SMOKE_TEST=1 cargo run # builds the UI without showing it, then exits
```

## Layout

- `src/config.rs`: round-trip parser and model
- `src/detect.rs`: OS discovery (firmware entries, partition scan), run on a worker thread
- `src/recovery.rs`: recovery entries built from an existing Linux entry
- `src/writer.rs`: privileged save with backup
- `src/ui.rs`: main window and the "Find Operating Systems" and "Add Recovery Entries" dialogs
- `src/main.rs`: entry point and `--detect`

## Ideas / TODO

- Add blank entries by hand
- Read UKI `.osrel` sections for nicer names
- Editors for the remaining global options (wallpaper, colours, `interface_branding`, `verbose`, …)
- Macro (`${NAME}=…`) editor
- Check how `default_entry` counts entries nested inside directories
- Validate paths (`boot():/…`, `guid(…)`) against the actual partitions
- Proper app icon, polkit policy and a PKGBUILD
