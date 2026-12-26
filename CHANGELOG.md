# Changelog

All notable changes to this project are documented here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and the project uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.0] - 2026-12-26

### Added

- Destinations take more tokens, replaced for each file: `{yyyy}`, `{MM}`, `{dd}`, `{ext}` and `{category}`, next to `{yyyy-MM}`.
- Rules can match file names with a regular expression. It ignores case, can never hang the app, and a mistake in it is explained when the rule is saved.
- Rules can ask for a file's age: created or modified more or less than a number of days ago.
- Rules can ask where a file was downloaded from (`github.com`, subdomains included), and `{source}` puts the site name in the destination. Only the site name is ever used: full addresses are not stored or logged.
- A rule can be limited to some of the watched folders.
- A rule can give files a new name when it moves them, for example `{yyyy}-{MM}-{dd} {name}`. The extension stays, characters Windows refuses are replaced, and an existing file is never overwritten.
- `{taken:yyyy-MM}` (also `{taken:yyyy}`, `{taken:MM}`, `{taken:dd}`) sorts photos by the day they were taken. It reads the photo's own date, then a date in the file name, then the last change.
- A rule can copy files instead of moving them. The original stays, a file is copied once per version, and undoing a copy sends only the copy to the Recycle Bin, and only while the original is still there.
- Rules are edited on a page of their own: conditions one below the other, tokens to click, messages at the field they belong to, and the files the rule would act on right now, before it is saved. Rules can be moved with buttons, the keyboard or by dragging, and leaving with unsaved changes asks first.
- History, a page of its own: every move, copy and removal by day and session, with search, filters and a period. One file or one whole session can be put back, and each file says what is in the way: its drive is not connected, it changed, or it is gone.
- Review shows pictures of images, videos and documents, as a list or as thumbnails. Several files can be picked with Shift, Ctrl+A or the arrow keys, and their folder changed in one go. Copies and old files say what will happen to them.
- Statistics on Home: files sorted and space saved in the last 12 weeks, by week and by file type. The counts are kept for about a year.
- "Sort these files once" on Home: drop files or folders on the window, or choose files, and see where the rules would put each one before anything moves. The folder they come from is not watched. Up to 2,000 files and folders at once.
- Optional Explorer menu entry "Sort with nousort" for files and folders (per user, off by default, removed again when switched off). `nousort sort <paths>` and `nousortctl sort <paths>` do the same: the files are sorted once, their folders are not watched. Files selected together in Explorer are sorted together, up to 2,000 at once.
- Home, Rules and Settings show which rule waits for which drive.
- The status line and the tray say what sorting waits for (hours, battery, a full-screen app).
- **Preview all rules** on the Rules page shows what all rules together, saved or not, would do with the files in the watched folders: how many files each rule takes and where they go, names that are taken, rules that fit the same files, and files no rule fits. It changes nothing. `nousortctl preview` prints the same, file by file.
- `nousortctl history`, `stats`, `large <folder>` and `empty <folder>` look things up without the app running, as text or with `--json`; `nousortctl undo <session>` undoes one session.
- Sorting can keep to chosen hours, stay quiet at others, and wait on battery or while a full-screen app runs (Settings > When to sort, all off by default). **Tidy up now** still works at any time.
- Light colours for the settings window, or the same as Windows (Settings > App > Appearance). It stays dark unless you change it.
- Clean-up, a page of its own with three lists: installers and archives older than a number of days (off by default, also listed in Review, unticked), the largest files, and empty folders. Nothing is removed until you pick it and confirm. It then goes to the Recycle Bin, never away for good, and can be undone. Each item is checked again first; files and folders of projects, Windows and programs stay, and so do watched folders.
- Presets, a page under Rules: ready-made rules (photos by month, screenshots, invoices, school and work documents, installers and more), added switched off at the top of the list. The same page makes a rule from files you drop or choose: it says what they share and fills in a new rule. Files picked in Review, and files no rule fits, can start a rule too.
- Many Review items can be decided at once, and files in Review have thumbnails.

### Fixed

- The rule editor no longer saves a different rule when a field is blank: a missing size or destination, an unknown `{token}`, an impossible path or a rule without conditions blocks Save, with a message on the field. The same check runs on import and before the settings are written. A size limit written by hand keeps its exact number of bytes until you change it.
- Undo no longer gives up on files it cannot put back right now (drive unplugged, no access, disk full, file open): the session stays undoable, also after a restart, and the next undo tries only what is left. A session that is still stuck is passed over on the second try, so older ones can be undone. Two files with the same name removed in one session are both restored.
- A rule whose destination drive is missing or full waits and goes on by itself when the drive is back or has room again (it used to stay off until a restart). The files it left behind are then sorted.
- Files you leave in place (undone, or skipped in Review) stay there for good, not for 30 days: nousort remembers them as long as they are there and unchanged, and writes the latest ones down within a second or two, however long the list is. What cannot be read at the start, because another program holds the file, is read later and never thrown away. A damaged `kept.json` is set aside as `kept.json.bad` with a note on Home.
- Damaged data files cost less: one bad byte in the undo journal loses that line instead of the whole history, a write cut short by a full disk no longer spoils the next entry, an unusable `config.toml` is always kept next to the new one, and a damaged file never replaces the good backup.
- Moves to another drive delete the original only after the copy is written out to the disk, has the full size, and the original did not change while it was copied.
- Folders in Windows, `Program Files`, `ProgramData`, `AppData`, the Recycle Bin or a project cannot be added as watched folders any more, and neither can `C:\Users`. Such a folder in an existing config stays watched, with a note on Home, and no longer blocks saving other settings.
- **Start with Windows** follows the program when its folder was moved or a new version sits elsewhere: the entry is corrected at the next start.
- Review follows changed rules: a file goes where the rules send it now, unless you picked its destination yourself, and leaves the list when no rule wants it or the file is gone. Long Review lists no longer slow the window down: with 100,000 files, too, only the rows near the screen are drawn.
- A scheduled duplicate scan that was cancelled or cut off is tried again after a day, not ten minutes later, and waits while the PC runs on battery. **Cancel** also works in the middle of a large file, and large files that did not change are not read again in the next scan.
- Settings works with the keyboard and a screen reader: rules open with Enter and move with Alt+Up / Alt+Down or two new buttons, the focus stays in place when the page updates, and messages are read out. A click is no longer lost when the page updates at that moment, or taken for the next item when the list changed meanwhile, and moving a rule keeps an unsaved edit.
- The settings window is sharp on every monitor: it follows the display scaling, also when it is moved to a monitor with another one.
- The programs carry version details, which Explorer, Task Manager and the Startup apps list show.
- A Review file with a folder you picked yourself is moved there, also when it had been listed as a duplicate of a file in the old folder.
- Review with tens of thousands of files stays quick: looking up a file no longer goes through the whole list, the window is told only what changed, and long lists are written to the disk less often.
- A list that could not be saved (disk full, no access) is saved again a little later, not only after its next change.
- A link to another folder (junction) that is made inside a watched folder is not followed: the files behind it stay where they are. A destination that is such a link to the file's own folder counts as that folder, so the file is not renamed again and again.
- An action is written to the undo journal before it is done, not only afterwards: a move that was cut short by a crash can be undone after the next start. A removal that was cut short is listed as not known when the file is gone, and before a file is deleted for good this is written out to the disk itself.
- Clean-up removes nothing while the undo journal cannot be written, and says so.
- Old installers and archives that lie in a watched folder itself are suggested soon after nousort starts, or after the setting is switched on, and not only when it is still running the next day.
- Folders given by their short name (`C:\Users\LONGNA~1\Downloads`): what was removed from them is found in the Recycle Bin again on undo, and new files with a `~` in their name are not missed.
- A session counts as undone only when all of it is. When a file cannot be put back, because a later session moved it on for example, nousort names it and says why, and the session can still be undone later from History. What was put back is recorded file by file, so an undo that was cut short can be finished.
- A Review file is never removed as a duplicate of itself: when its folder was replaced by a link to the place of the other copy, it stays.
- "Sort with nousort" and `nousortctl sort` take ordinary paths only, not device paths. Files chosen while nousort is quitting are not dropped any more: it starts again for them, and says so when it cannot.
- "Undo" always means the session with the latest action, also when an earlier one was only completed after a restart, and pressing it again while it is at work does not undo the one before as well. The **Undo** button in a notification undoes the session it is about, whatever was sorted since.
- Permanent removal is limited to the files the confirmation listed: a file that became a duplicate in the meantime stays and asks again.
- Processing Review, cleaning up and removing duplicates go on in the background in small steps: everything else keeps answering, a bar at the bottom of the window shows how far it is, and **Stop** leaves out the rest. A file you choose to keep meanwhile is left out at once. Undo stops it as well and takes back what was done. Undo and **Put back** work in the same way: when they are stopped, the rest can still be undone.
- README: a skipped Review file and a file that undo put back as ` (2)` do stay where they are after a restart, and `{yyyy-MM}` uses your local time.

## [0.1.0] - 2026-11-16

First release.

### Added

- Watched folders with an Automatic or Manual mode each, optional subfolders, and `ReadDirectoryChangesW` watchers with a rescan at startup and on overflow. A watcher whose folder disappears is re-armed when it comes back.
- First-run defaults: Downloads (Automatic) and Desktop (Manual), found through Windows known-folder IDs. Files already in a newly watched folder go to Review.
- Ordered rules (first match wins) with categories, extra extensions, name globs, size conditions, a conflict policy, and destination placeholders: `{Downloads}`, `{Desktop}`, `{Documents}`, `{Pictures}`, `{Videos}`, `{Music}`, `{Profile}` and `{yyyy-MM}`. Eleven default rules.
- Safety filters: a stability wait, skipping files that are open, downloads in progress, hidden and system files, shortcuts, `AppData`, dot folders, cloud placeholders and project folders.
- Moves that never overwrite: ` (2)`, ` (3)`… names or skip, `\\?\` long paths, cross-drive moves.
- Duplicate check at the destination, confirmed by a full BLAKE3 hash, with Remove, Ask or Keep both.
- Full-drive duplicate scan (size, then the first 64 KB, then the full hash), cancellable, with exclusions, keep policies, and an optional weekly or monthly report.
- Recycle Bin removal by default. Permanent delete is opt-in, confirmed every time, and never done in the background.
- Session journal with repeatable "Undo last session", including restore from the Recycle Bin.
- Review queue for Manual folders, key files, duplicates set to Ask, and backlog files.
- Settings window (WebView2) with six sections: Home, Watched folders, Rules, Review, Duplicates and Settings. Rules can be imported and exported as JSON.
- Tray menu, Windows notifications with action buttons, and Start with Windows.
- `nousortctl` with `status`, `tidy`, `pause [min]`, `resume`, `scan`, `undo`, `settings` and `quit`.
- English and Bahasa Indonesia, following the Windows display language by default.
- `NOUSORT_CONFIG_DIR` sandbox mode for testing: no watched folders on first run, and its own single-instance names so it never meets the normal app.
- Cross-drive moves through a `.nousort-partial` temporary copy; a copy whose original cannot be removed is taken back and reported.
- Files you leave in place (undone, or skipped in Review) are remembered for 30 days, until they change.
- Duplicate-scan removal only for groups you tick, with a confirmation; the scan skips dot, hidden, system, OS and project folders.
- Drive roots, the user folder and the Windows folder cannot be watched.
