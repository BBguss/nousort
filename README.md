<div align="center">

<img src="crates/nousort/assets/icon/logo.png" alt="nousort" width="96">

# nousort

**An automatic file organizer for Windows, written in Rust.**

nousort watches the folders where files pile up, such as Downloads, Desktop and
screenshot folders, and moves each new file to where it belongs. It never overwrites
a file, and every action can be undone.

[![CI](https://github.com/BBguss/nousort/actions/workflows/ci.yml/badge.svg)](https://github.com/BBguss/nousort/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/BBguss/nousort?sort=semver)](https://github.com/BBguss/nousort/releases)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue)](#license)
[![Platform: Windows 10 | 11](https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-0078D6)](#requirements)
[![Rust](https://img.shields.io/badge/rust-stable-orange?logo=rust)](https://www.rust-lang.org)

English · [Bahasa Indonesia](README.id.md)

</div>

## Features

- **Sorts new files by rules.** Rules are checked from top to bottom; the first match decides the destination. Eleven sensible defaults are included (pictures, videos, music, PDFs, Office files, text, keys, installers, archives).
- **Automatic or Manual, per folder.** Automatic folders move files as soon as they are finished. Manual folders collect them in **Review** until you approve.
- **Duplicate handling.** A new file that is byte-identical to one already at its destination is removed instead of moved. A full-drive scan finds duplicate groups across your drives and lets you choose which copies go.
- **Undo.** Every batch is a session in a journal. **Undo last session** puts files back, and can be repeated to walk back through earlier sessions.
- **Look before you leap.** The rule editor shows which files a rule would act on before you save it, and **Preview all rules** (or `nousortctl preview`) shows what all rules would do with the files in the watched folders, without touching any.
- **History.** Every move, copy and removal, by day and session, with search. One file or one session can be put back.
- **Clean-up on request.** Lists old installers and archives, the largest files and empty folders. What you pick and confirm goes to the Recycle Bin.
- **Tray and CLI.** Pause, tidy up and undo from the tray, or script it with `nousortctl`.
- **English and Bahasa Indonesia.** Follows the Windows display language, or pick one in Settings.
- **Small and native.** Two Rust executables, no installer, no services.

## Safety guarantees

nousort moves your files, so these rules come first:

- **Nothing is overwritten.** A name that already exists at the destination gets a ` (2)`, ` (3)`… suffix, or the file is skipped if the rule says so.
- **Duplicates are confirmed by a full hash.** Same size is only a hint. A copy is removed only after the full content of both files is hashed (BLAKE3) and found identical, and it is checked again just before removal. Similar names with different content are never duplicates. Hard links to the same file are not duplicates either.
- **The Recycle Bin is the default.** Removed files go to the Recycle Bin. Permanent delete has to be picked in Settings, asks for confirmation every time, and never happens in the background: in Automatic mode, duplicates go to Review instead. If a file cannot go to the Recycle Bin (no bin on that drive, the path is too long, the file is too large for the bin), it is not deleted: an arriving duplicate goes to Review, and a scan copy is skipped.
- **Undo is available.** Moves are put back, and recycled files are restored from the Recycle Bin. Permanent deletes cannot be undone and are labelled as such.
- **Files in use are left alone.** A file is moved only after its size and write time have stayed unchanged for the stability wait (10 s by default) and, with **Skip files that are open** on (the default), only when it can be opened exclusively. Downloads in progress (`.crdownload`, `.part`, `.tmp`, `.download`) are skipped by default (the list is editable in Settings).
- **Moves between drives cannot leave half a file.** A move to another drive first copies to `<name>.nousort-partial`, checks that the copy is complete and written to the disk, gives it its final name, then removes the original. If the original cannot be removed, the copy is taken back and the move is reported as failed. A `.nousort-partial` file left by a crash is never sorted and is reported at startup; delete it yourself.
- **Project and system folders are never touched.** Anything at or below a folder that contains `.git`, `package.json`, `Cargo.toml`, `*.sln` and similar markers is skipped. So are hidden and system files, shortcuts (`.lnk`), `desktop.ini`, dot folders, cloud placeholder (online-only) files, and the folders `AppData`, `Windows`, `Windows.old`, `Program Files`, `Program Files (x86)`, `ProgramData`, `$Recycle.Bin` and `System Volume Information`.
- **No whole drives, system or project folders.** A drive root (`C:\`), your user folder itself (`C:\Users\you`) or one above it, folders in Windows, `Program Files`, `ProgramData` or `AppData`, and project folders (while **Skip project folders** is on) cannot be added as watched folders; Settings says why. A folder like that from an older version stays watched, with a note on Home.
- **Duplicate removal acts only on what you ticked.** In the scan results, groups start unticked. **Remove** touches only the groups you ticked among those shown, and asks for confirmation with the number of groups, files and bytes first.
- **Existing files are never moved silently.** When you start watching a folder, the files already in it go to Review, whatever its mode. Only files that arrive later follow Automatic or Manual.

## Requirements

- Windows 10 or 11, 64-bit
- **WebView2 runtime** for the settings window. It is built into Windows 11 and installed with Edge on Windows 10.

## Install

1. Download `nousort-<version>-windows-x64.zip` from [Releases](https://github.com/BBguss/nousort/releases) and extract it to a folder of your own, for example `C:\nousort\`.
2. Run `nousort.exe`. The tray icon appears.
3. Click the tray icon to open the settings window.

> The binaries are not code-signed yet, so SmartScreen may warn on first launch.
> Choose **More info › Run anyway**, or build from source.

### First run

On first run nousort writes a default configuration:

- **Watched folders:** your **Downloads** (Automatic) and **Desktop** (Manual). They are found through Windows known-folder IDs, so redirected and OneDrive folders work.
- **Rules:** the eleven default rules below.
- **Start with Windows** is on by default, so nousort adds itself to `HKCU\…\Run`. Turn it off in **Settings › App** if you prefer to start it yourself.

The files that are already in Downloads and Desktop are not moved. They wait in **Review** until you process them.

### The eight sections

| Section | What it does |
|---|---|
| **Home** | Today's tiles (moved, duplicates removed, waiting in Review, skipped), statistics of the last 12 weeks, recent activity, quick actions (**Tidy up now**, **Scan for duplicates**, **Undo last session**), **Sort these files once** for files you drop on the window or choose, your watched folders, and Pause. |
| **Watched folders** | Add or remove folders, choose Automatic or Manual for each, and decide whether subfolders are included. Screenshots and Captures folders are offered as one-click suggestions when they exist. |
| **Rules** | The ordered rule table. Drag rows (or press Alt+Up / Alt+Down) to reorder, click a row to edit it on a page of its own, test a file name, preview all rules on your files, and import or export the rules as JSON. **Presets** adds ready-made rules, switched off, and makes a rule from files you choose. |
| **Review** | Files waiting for your approval, as a list or as pictures, with their destinations. Change the destination of one or several files, keep a duplicate, then **Process N files** or **Skip all**. |
| **History** | What nousort did, by day and session, with search, filters and a period. **Put back** one file or one session. |
| **Duplicates** | The full-drive duplicate scan and its results. |
| **Clean-up** | Old installers and archives (off by default), the largest files, and empty folders. Nothing is ticked for you, and what you remove goes to the Recycle Bin. |
| **Settings** | How files are removed, when to sort (hours, quiet hours, battery, full screen; all off by default), timing and safety, duplicate behaviour, and the app (start with Windows, the Explorer entry, notifications, language, dark or light colours, log). |

## Watched folders

Each watched folder has a mode:

- **Automatic** moves a new file as soon as it is stable. Key files (`.pem`, `.key`, `.pfx`, `.p12`, `.ovpn`) are the exception: they always go to Review.
- **Manual** puts new files in Review with their proposed destination. Nothing moves until you click **Process**.

**Subfolders** is off by default, so your own subfolders are left alone unless you opt in. Turning it on later treats the files already in the subfolders like existing files: they go to Review. A watched folder inside another watched folder keeps its own mode. A file already in its rule's destination is left where it is. Rule destinations are never watched, even when they sit inside a watched folder (for example `Downloads\Installers`), so sorted files are not sorted again.

**Tidy up now** rescans every watched folder, even while paused. Automatic folders move their files; Manual folders only fill Review, and the Review section opens if anything is waiting.

Changes are picked up with `ReadDirectoryChangesW`. A rescan runs at startup and whenever the watcher overflows, so files that arrive while nousort is not running are still handled.

## Rules

A rule has:

- **Category or extensions:** one of the built-in categories and/or extra extensions such as `heic raw`.
- **Name pattern (optional):** globs with `*` and `?`, separated by `|`, matched case-insensitively. Example: `screenshot*|screen shot*`.
- **Regular expression (optional):** looked for anywhere in the name, ignoring case. With a name pattern set too, both must match.
- **Size (optional):** smaller or larger than a number of MB.
- **Age (optional):** created or last changed more or less than a number of days ago. Files are looked at again once a day.
- **Downloaded from (optional):** sites such as `github.com`, subdomains included. Windows keeps this with most downloads; nousort only uses the site name, never the full address.
- **Watched folders (optional):** the rule is only for files found in these.
- **Destination**, or **leave in place**.
- **Move or copy.** A copied file stays where it is and is copied once for each version of it.
- **New name (optional):** a template with the placeholders below and `{name}`, for example `{yyyy}-{MM}-{dd} {name}`. The extension always stays.
- **If the name exists:** add a number ` (2)` (default) or skip the file.

The first enabled rule that matches wins. **Test rules** shows which rule a file name hits and where it would go.

### Default rules

| # | If | Move to |
|---|---|---|
| 1 | name `screenshot*` or `screen shot*`, image | `{Pictures}\Screenshots\{yyyy-MM}` |
| 2 | Images: jpg jpeg png gif webp heic heif bmp tif tiff avif svg | `{Pictures}` |
| 3 | Videos: mp4 mkv mov avi webm wmv flv 3gp m4v | `{Videos}` |
| 4 | Audio: mp3 m4a wav flac ogg opus aac wma | `{Music}` |
| 5 | pdf | `{Documents}\PDF` |
| 6 | doc docx xls xlsx ppt pptx odt ods odp rtf | `{Documents}\Office` |
| 7 | txt md csv json xml log | `{Documents}\Text` |
| 8 | Keys: pem key pfx p12 ovpn | `{Documents}\Keys` |
| 9 | exe msi msix appx apk | `{Downloads}\Installers` |
| 10 | zip rar 7z tar gz tgz xz | `{Downloads}\Archives` |
| 11 | anything else | leave in place |

### Placeholders

Destinations can use these placeholders:

| Placeholder | Means |
|---|---|
| `{Downloads}` `{Desktop}` `{Documents}` `{Pictures}` `{Videos}` `{Music}` | That Windows known folder, wherever it really is (redirected or OneDrive folders included). It must come first in the path. |
| `{Profile}` | Your user profile folder, `%USERPROFILE%`. |
| `{yyyy-MM}` | The year and month of the file's last-write time (your local time), such as `2026-11`. It can appear anywhere after the first part. |
| `{yyyy}` `{MM}` `{dd}` | The parts of that date on their own. |
| `{taken:yyyy-MM}`, `{taken:yyyy}`, `{taken:MM}`, `{taken:dd}` | When a photo was taken: the date in the photo, else one in the file name, else the last-write time. |
| `{ext}` `{category}` | The extension and the category of the file. |
| `{source}` | The site the file was downloaded from. |

A destination without a placeholder is used as written when it starts with a drive (`D:\Archives`) or `\\`. Otherwise it is taken relative to your user profile.

## Duplicates

**On arrival.** With **Check destination for duplicates** on (the default), nousort compares a new file with the files of the same size in its destination folder. If one is identical by full hash, the action in **Settings › Duplicates** applies:

- **Remove** (default): the new copy goes to the Recycle Bin.
- **Ask**: the file goes to Review, marked as a duplicate.
- **Keep both**: the file is moved with a ` (2)` name.

**Full-drive scan.** In **Duplicates**, pick the drives (fixed drives are checked, USB drives are not) and start a scan:

1. Files are grouped by size; files under 1 KB are ignored.
2. Same-size files are compared by the hash of their first 64 KB.
3. Remaining candidates are compared by the BLAKE3 hash of their full content.

Default exclusions are `Windows`, `Program Files*`, `ProgramData`, `$Recycle.Bin`, `System Volume Information`, `AppData`, `node_modules` and `.git`, and you can edit the list. Whatever the list says, the scan never enters dot folders, hidden or system folders, the Windows and program folders listed under [Safety guarantees](#safety-guarantees) and, with **Skip project folders** on, project folders; a group with a copy in such a folder is not shown. Groups are listed largest first. The keep policy (**keep the sorted copy**, **keep newest**, **keep oldest**) pre-selects one copy per group, and you can flip any copy. Every group keeps at least one copy. Tick the groups you want cleaned (or **Select all shown**); **Remove N copies** removes the extra copies of the ticked groups as one undoable session, after a confirmation.

A scheduled scan (Off / Weekly / Monthly, default Weekly) only produces a report and a notification. Removal always needs you. It does not start while the PC runs on battery, and one that was cancelled or cut off is tried again a day later.

## Command line

`nousortctl.exe` talks to the running nousort:

```text
nousortctl status          print what nousort is doing
nousortctl tidy            sort everything in the watched folders now
nousortctl pause [min]     pause for <min> minutes, or until resumed
nousortctl resume          resume after a pause
nousortctl scan            scan fixed drives for duplicates (report only)
nousortctl undo [session]  undo the last session, or the one with this number
nousortctl sort <paths>    sort these files, or the files in these folders, once
nousortctl settings        open the settings window (starts nousort if needed)
nousortctl quit            stop nousort

nousortctl preview         what would happen to the files in the watched folders
nousortctl history [text]  what was done, newest first, with session numbers
nousortctl stats           files sorted and space freed
nousortctl large <folder>  the largest files below a folder
nousortctl empty <folder>  the empty folders below a folder
```

The last five only look: they change nothing, also work while nousort is not running, and print JSON with `--json`.
`sort` does not start watching the folder. It leaves hidden and system files, project folders and the folders of Windows alone, like everything else does, and starts nousort if needed.

Example: `nousort running · watching 2 of 2 folders (1 automatic, 1 manual) · today: 3 moved, 1 duplicate removed, 0 skipped · 2 in Review`.

Exit codes: 0 success, 1 when nousort is not running or did not answer, 2 for a usage error.
Running `nousort.exe` a second time opens the settings window of the running copy.

## Files and folders

| What | Where |
|---|---|
| `config.toml` (and `config.toml.bak`), `review.json`, `journal.jsonl`, `scan.json`, `schedule.json`, `hashes.json` (hashes of large files, without their names), `kept.json` (files you chose to leave in place, remembered while they are there and unchanged; `kept.json.new` holds the latest ones until the list is written), `copied.json` (which files copy rules already copied), `stats.json` (counts per day and file type), `status.txt` (reply to `nousortctl status`) | `%APPDATA%\nousort\` |
| `*.bad` (an unreadable `config.toml` or `review.json`, kept aside) | `%APPDATA%\nousort\` |
| Log (`nousort.log`, and `nousort.log.old` after 1 MB) | `%LOCALAPPDATA%\nousort\` |
| Notification icon `nousort.png` | `%LOCALAPPDATA%\nousort\` |
| WebView2 data | `%LOCALAPPDATA%\nousort\webview2\` |

The config is saved atomically, and the previous version is kept as `config.toml.bak`. If `config.toml` cannot be read, the backup is used and Home shows a note. The undo journal keeps 30 days by default.

**`NOUSORT_CONFIG_DIR`.** When this environment variable is set, everything nousort writes goes into that folder instead (the log into `<dir>\log\nousort.log`). In this sandbox mode nousort never writes the Run key, uses a separate notification ID, and starts with **no watched folders** (add test folders yourself). It is also a separate instance: it neither hands off to nor receives commands from the normal nousort or another sandbox. `nousortctl` talks to the sandbox only when it runs with the same `NOUSORT_CONFIG_DIR`. It is meant for testing:

```powershell
$env:NOUSORT_CONFIG_DIR = "$env:TEMP\nousort-test"
.\nousort.exe
```

### Registry

nousort writes only these keys, all under `HKEY_CURRENT_USER`:

| Key | Value | When |
|---|---|---|
| `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` | `nousort` | Only while **Start with Windows** is on. It is removed when you turn the switch off. |
| `HKCU\Software\Classes\AppUserModelId\nousort.app` | display name and icon for notifications | Written at every start, so Windows can show nousort's toasts. |
| `HKCU\Software\Classes\*\shell\nousort.sort` and `HKCU\Software\Classes\Directory\shell\nousort.sort` | the Explorer entry **Sort with nousort** | Only while **Explorer right-click entry** in **Settings › App** is on (off by default). They are removed when you turn it off. On Windows 11 the entry is probably under **Show more options**. |

## Uninstall

1. Quit nousort: tray menu › **Quit**, or `nousortctl quit`.
2. Remove the autostart entry. Turning **Start with Windows** off before quitting does this; otherwise:
   ```powershell
   Remove-ItemProperty -Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name nousort -ErrorAction SilentlyContinue
   ```
3. Remove the notification ID:
   ```powershell
   Remove-Item -Path 'HKCU:\Software\Classes\AppUserModelId\nousort.app' -Recurse -ErrorAction SilentlyContinue
   ```
4. Remove the Explorer entry, if you turned it on and did not turn it off again:
   ```powershell
   Remove-Item -LiteralPath 'HKCU:\Software\Classes\*\shell\nousort.sort', 'HKCU:\Software\Classes\Directory\shell\nousort.sort' -Recurse -ErrorAction SilentlyContinue
   ```
5. Delete the program folder and the data folders:
   ```powershell
   Remove-Item -Recurse -Force C:\nousort, "$env:APPDATA\nousort", "$env:LOCALAPPDATA\nousort"
   ```
   Use your own program folder if you extracted nousort somewhere else. Deleting `%APPDATA%\nousort` also deletes the undo journal, so do it only once you no longer need to undo anything.

Your sorted files stay where nousort put them.

## Building from source

The repository is a Cargo workspace:

- **`nousort-core`** is platform-independent: config, rules, classification, filters, duplicate grouping, journal and Review queue. It builds and tests on any OS with `cargo test -p nousort-core`. The settings page has tests too, which need only [Node.js](https://nodejs.org): `node --test crates/nousort/tests/page/page.test.cjs`.
- **`nousort`** is the Windows app. It produces `nousort.exe` (tray and settings) and `nousortctl.exe` (console).

On Windows with the MSVC toolchain: `cargo build --release`.
From Linux, cross-compile with [cargo-xwin](https://github.com/rust-cross/cargo-xwin):

```sh
cargo xwin build --release --target x86_64-pc-windows-msvc
```

To pack a release zip yourself, put both exes and `THIRD-PARTY-NOTICES.txt` in `out/`:

```sh
mkdir -p out
cp target/release/nousort.exe target/release/nousortctl.exe out/
sh scripts/notices.sh x86_64-pc-windows-msvc > out/THIRD-PARTY-NOTICES.txt
sh scripts/dist.sh          # writes dist/nousort-<version>-windows-x64.zip
```

## Known limitations

- **Recycle Bin restore is best effort.** Undo looks the item up in the Recycle Bin and restores it. If it has been emptied or restored by hand, undo reports it as "could not undo". A restore that the shell finishes more than 30 s late has not been tested.
- **Notification buttons work only while nousort is running.** Clicking an old toast in the Action Center after a restart does nothing.
- **Large files can delay other work.** Hashing a very large file, or copying one to another drive, holds up the engine until it finishes. The settings window stays responsive.
- **Recycle Bin size is estimated.** When Windows does not record the bin's maximum size, nousort assumes 5 % of the drive. A file near the real limit could make Windows ask before deleting it permanently.
- **Case-insensitive names use simple lowercasing,** not the exact NTFS upcase table. This matters only for rare non-Latin names that differ only in case.
- **Undo history expires per entry.** After 30 days (the default), entries are pruned one by one, so a session at the edge may only be partly undoable.
- **Not verified on every setup:** a cross-drive move whose source cannot be deleted after copying, real tray and toast clicks, and the permanent-delete confirmation dialog were checked in code and unit tests, not on a live desktop.
- **No code signing** yet, so SmartScreen may warn.

## License

nousort is licensed under either the [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE) license, at your option.
Third-party crate licenses are listed in `THIRD-PARTY-NOTICES.txt` in the release zip.
Unless you state otherwise, any contribution you submit is licensed under the same terms.
