# Changelog

Notable changes to limine-config. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [0.1.1] - 2026-12-19

### Added

- An "Administrator Access Needed" page with an **Unlock…** button, shown while
  the config can't be read without a password.
- Recovery entries for unified kernel images (`protocol: efi` with a Linux
  `.efi` file), including their `-fallback.efi` images.
- "Recovery Entries" explains why an option can't be used with a unified kernel
  image: Secure Boot is on, or the entry has no `cmdline` of its own.

### Changed

- Reloading asks for your password again if the config is only readable by root.
- The fallback initramfs option is left unticked, with a warning, when the app
  isn't allowed to check that the image exists.

### Fixed

- The config can now be opened when `/boot` is only accessible to root. The app
  asks for your password (through `pkexec`) to find and read it. Before, it
  reported "No limine.conf found", or "Permission denied" if given the path.
- "Recovery Entries" no longer says "No Linux entries" when all your Linux
  entries are unified kernel images.
- The boot partition is now identified correctly when `/boot` is only accessible
  to root. Before, the check for a fallback image was skipped.
- Recovery entries now handle `kernel_cmdline`, Limine's alias for `cmdline`.
  Before, the recovery argument was added as a second command line.

### Known issues

These apply when `/boot` is only accessible to root:

- "Find Operating Systems" can't recognise Limine's own bootloader there and may
  offer it as a new entry (for example "UEFI OS").
- "Recovery Entries" shows Memtest86+ as not installed even if it is, and can't
  check whether fallback images exist.
- `limine-config --detect` doesn't ask for a password, so it can't tell which
  systems are already in the menu.

## [0.1.0]

### Added

- Editing of the menu timeout and default entry.
- Renaming, editing, removing and drag-to-reorder for boot entries.
- Recovery entries: rescue mode, emergency shell, root shell without systemd,
  fallback initramfs and Memtest86+.
- Search for other operating systems, using the firmware's UEFI boot entries and
  a scan of FAT/EFI partitions, also available as `limine-config --detect`.
- Lossless saving: lines you didn't touch are written back byte-for-byte.
- Saving through `pkexec` when the config is root-owned, with a backup of the
  previous version.
- `install.sh` for installing and uninstalling, with a desktop entry.
