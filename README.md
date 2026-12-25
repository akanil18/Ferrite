# Ferrite

**A fast, keyboard-first desktop file explorer, written in Rust.**

Ferrite uses Miller columns with a live preview, a command palette, Vim-style
modes, instant search across your files, tiling panes and an embedded terminal.
It has a warm-dark theme with rust accents. Every keypress responds within one
frame, because the UI thread never waits on the disk.

Runs on **Windows, Linux and macOS**.

---

## Contents

- [Features](#features)
- [Getting started](#getting-started)
- [Keyboard shortcuts](#keyboard-shortcuts)
- [Configuration](#configuration)
- [Languages](#languages)
- [Remote folders](#remote-folders)
- [Plugins](#plugins)
- [Architecture](#architecture)
- [Development](#development)
- [Roadmap and known limitations](#roadmap-and-known-limitations)
- [License](#license)

---

## Features

### Browsing
- **Miller columns + live preview:** parent, current and child folders side
  by side. The preview never blocks navigation.
- **Large folders open instantly:** rows stream in, and only visible rows are
  drawn. A 100,000-file folder shows its first rows in about 16 ms and
  scrolls at 60 fps.
- **Rich previews:**
  - code with syntax highlighting;
  - Markdown, with `$…$` and `$$…$$` math shown as Unicode (∑, √, ℝ, x²);
  - images (with resolution and size);
  - zip/tar/tar.gz contents, without extracting; `l`/`Enter` browses into an archive like a folder (files preview from inside it), `Shift+E` extracts here, "Extract to…" asks where (unsafe `..` paths are refused);
  - the first page of PDFs;
  - plain text.
- **Tabs and tiling panes:** split vertically or horizontally, each pane with
  its own folder. Drag files between panes, or copy/move to the other pane
  with a key.
- **More windows:** "New window" opens the current folder in another window,
  and dragging a tab down off the tab strip moves it into its own window.
- **Workspaces:** save your tabs and panes under a name and restore them with
  `Ctrl+1..9`.

### Keyboard first
- **Command palette** (`Ctrl+K`): fuzzy-search every action, with its
  shortcut shown.
- **Hint mode** (`f`): every visible row gets a 1–2 letter label; type it to
  jump there.
- **Vim-style modes and marks:**
  - NORMAL and VISUAL modes (`v` + `j/k` selects ranges);
  - `m<letter>` sets a mark and `'<letter>` jumps back to it.
- **Editable path bar** (`Ctrl+L`): type a path with ghost-text completion
  and a dropdown; `Tab` completes. It also takes `~`, `%APPDATA%`, `$HOME`
  and `shell:Downloads`, and a program such as `cmd`, `wt` or `code .`
  starts in the current folder (a file or folder with that name wins; turn
  it off with `run_commands = false` under `[path_bar]` in `config.toml`).
  On Windows, `\\server` lists the server's shared folders, and going up
  from a share leads back to its server.
- **Servers as folders** (optional): `sftp://me@host/srv/www` and
  `s3://bucket/photos` open in columns like any folder. See
  [Remote folders](#remote-folders).

### Finding things
- **Search** (`/`): searches every indexed file as you type, with filter
  chips such as `ext:pdf`, `size:>1mb` and `modified:<7d`, and a live result
  count. `content:word` (or `content:"two words"`) searches inside the files
  under the current folder instead, showing each file's first matching line;
  binary files, files over 32 MB and `.git`/`node_modules`/`target` are
  skipped. Lowercase text ignores case.
  The index is saved, so search works right after start; on Windows only the
  folders that changed since then are read again.
- **Frecency jump** (`z` or `Ctrl+P`): jump to folders ranked by how often
  and how recently you visit them.
- **Timeline** (`Shift+T`): recently changed files from all indexed folders,
  grouped into Today, Yesterday and This week.

### File operations
- Copy, cut, paste, new folder and compress to zip.
- Deleting moves files to the system trash; nothing is ever deleted
  permanently.
- **Undo / redo** (`Ctrl+Z` / `Ctrl+Shift+Z`) for move, copy, rename and
  delete. Each operation runs as one transaction and rolls back if it fails.
- **Name clashes** on copy or move ask what to do: `O` overwrite (the old one
  goes to the trash, so undo brings it back), `S` skip, `K` keep both, `A` for
  all of them.
- **Fast, crash-safe copies:** several files at once on SSDs, one at a time on
  hard disks, keeping times, attributes and alternate data streams. The status
  bar shows files, bytes, speed and time left. "Pause or resume" and "Cancel
  the running copy or move" are in the palette (cancelling rolls back); bind
  them in `keys.toml` as `pause_file_operation` and `cancel_file_operation`.
  If Ferrite or the PC goes down in the middle, the next start offers to
  resume, undo or leave it. `verify = true` under `[copy]` in `config.toml`
  compares every copied file with its original.
- **Bulk rename** (`Ctrl+R`): selected names open as editable text, one per
  line, with multi-cursor editing. `:w` or `Ctrl+S` applies, after checking
  for name collisions.

### Insight
- **Git badges:**
  - `M` (modified) and `A` (added) on files and folders;
  - ignored files are dimmed;
  - the branch and ahead/behind counts show in the path bar.
- **Size bars:** each row's share of the folder's size is drawn behind it.
- **Disk map** (`Shift+M`): a treemap of everything in the current folder,
  folders inside folders, that updates as files change. Files are colored by
  type, so one huge file deep down stands out. Point at a block for its path
  and size; click a folder to zoom in.
- **Analyze drive** (command palette, or `A` in Drives): scans a whole drive,
  system folders included, and shows its disk map as the scan goes. Space in
  folders you can't read is a gray block. The scan is saved: next time it
  opens at once and only folders that changed are read again (NTFS drives).
  - **As administrator** (`Shift+Enter`, Windows, NTFS): reads the drive's
    file table instead of its folders, after the Windows prompt. That is much
    faster and leaves no folder out. Ferrite itself stays a normal program:
    a helper reads the table, only ever for reading, and exits.
  - Sizes are the length of the files, as "Size" in Explorer. The file table
    scan counts a file with several hard links once; a folder scan counts it
    at every link. Alternate data streams are not counted.
  - After a scan of the drive that holds your indexed folders, search (`/`)
    covers the whole drive for the session.

### Built in
- **Embedded terminal** (`Ctrl+T`): follows the explorer's folder, and `cd`
  in the terminal moves the explorer.
- **Config files and Lua plugins:**
  - `theme.toml` and `keys.toml` apply as soon as you save them;
  - plugins can add previewers and palette commands.

---

## Getting started

### Download

Release packages are on the
[Releases page](https://github.com/akanil18/Ferrite/releases), built by
`.github/workflows/release.yml` when a `v*` tag is pushed. Each one includes
the pdfium library for PDF previews; the fonts are built into the program.

| Platform | Package | Install |
|---|---|---|
| Windows (x64) | `Ferrite-<version>-windows-x64.zip` | Unzip anywhere and run `ferrite.exe` |
| Linux (x64) | `ferrite_<version>_amd64.deb` or `.tar.gz` | `sudo apt install ./ferrite_<version>_amd64.deb`, or unpack and run `ferrite` |
| macOS (Apple silicon) | `Ferrite-<version>-macos-arm64.dmg` | Drag Ferrite to Applications. The app is not signed: the first time, right-click it and choose Open |

Settings live in the config folder listed under [Configuration](#configuration).
Before a release, run the manual checks in
[`docs/release-checklist.md`](docs/release-checklist.md).

### Build from source

#### Requirements
- **Rust 1.92** or newer (`rustup update`).
- A **C compiler**, to build the bundled Lua interpreter: MSVC Build Tools on
  Windows, Xcode Command Line Tools on macOS, `gcc` or `clang` on Linux.
- **Linux only:** the usual libraries for an eframe/winit app, such as
  `libxkbcommon`, Wayland or X11 libraries, and OpenGL.

#### Build and run

```sh
git clone https://github.com/akanil18/Ferrite.git
cd Ferrite
cargo run -p ferrite --release              # opens the current folder
cargo run -p ferrite --release -- ~/Projects # or a folder of your choice
```

#### Command line and default file manager

`ferrite <folder>` opens a folder, and `ferrite <file>` opens its folder with
the file selected. Explorer's arguments work too (`/select,<file>`,
`/root,<folder>`, `/e`, `/n`), so tools that start `explorer.exe` can start
Ferrite instead. A second launch hands its folder to the Ferrite that is
already running, which opens it in a new tab and comes to the front;
`--new-window` starts a separate Ferrite.

On Windows, the palette command "Make Ferrite the default file manager"
makes folders open in Ferrite (double-clicking a folder on the desktop,
"Open folder" in other apps, drives in This PC) and points Win+E at it. It
writes only to your own registry hive, so it needs no admin rights:

- `HKCU\Software\Classes\Directory\shell\ferrite`,
  `Directory\Background\shell\ferrite` and `Drive\shell\ferrite`: an
  "Open in Ferrite" verb running `"ferrite.exe" "%V"`;
- the default value of `Directory\shell` and `Drive\shell` set to `ferrite`
  (the previous values are kept in `HKCU\Software\Ferrite\DefaultFileManager`);
- `CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\opennewwindow\command`
  for Win+E (skipped when something else already set it).

"Restore File Explorer as default" removes these keys and puts the old
values back. Run either command again after moving `ferrite.exe`. "Show in
folder" in browsers and some other apps talks to Explorer directly, not
through these keys, so it still opens File Explorer.

### PDF previews

PDF support is built in by default (`--no-default-features` leaves it out).
It loads the [pdfium](https://github.com/bblanchon/pdfium-binaries) library
at run time; release packages include it. For a source build, download the
`chromium/8179` build for your platform and put `pdfium.dll`,
`libpdfium.so` or `libpdfium.dylib` in one of these places (searched in
order):

1. the folder or file named by the `FERRITE_PDFIUM` environment variable;
2. next to the Ferrite executable (e.g. `target/release`);
3. `../lib/ferrite` next to the executable (the Linux package) or
   `../Frameworks` (the macOS app);
4. `pdfium` in the config folder;
5. the system library path.

Without it, the preview pane says what is missing and lists those folders.

---

## Keyboard shortcuts

Every shortcut can be changed in [`keys.toml`](#keystoml). Ferrite has two
sets of keys, chosen on first run and later with **Choose keys** in the
command palette:

- **Vim-style** (the tables below): letters move and run commands.
- **Windows-style**: File Explorer's keys. Arrows move; `Backspace` /
  `Alt+↑` go up; `Ctrl+F` / `F3` search; `Alt+D` / `F4` / `Ctrl+L` edit the
  path; `Ctrl+T` / `Ctrl+W` open and close tabs; `Ctrl+N` opens a new window; `Alt+P` toggles the
  preview; `Alt+Enter` shows Properties; `Ctrl+Shift+T` toggles the
  terminal. Typing letters jumps to the first matching name (pause a second
  to start a new name), and repeating one letter cycles through names that
  start with it. `F2`, `Delete`, `F5`, `Ctrl+Shift+N`, `Ctrl+C/X/V/Z/Y` and
  `Alt+←/→` work as in Explorer.

| Key | Action |
|---|---|
| `j` / `k`, arrows | Move down / up |
| `h` / `l`, `Backspace` / `Enter` | Parent folder / open (files open in their default app; folder shortcuts open in Ferrite) |
| `Ctrl+Shift+Enter` | Run as administrator (Windows; palette: "Open with…" on Windows, "Show in system file manager") |
| `Alt+←` / `Alt+→`, mouse back / forward buttons | Back / forward through visited folders |
| `PageUp` / `PageDown`, `Home` / `End`, `Shift+G` | Jump by page, to the first item, to the last item |
| `Space` | Toggle preview |
| `Ctrl+K` | Command palette |
| `f` | Hint-mode jump |
| `z` / `Ctrl+P` | Frecency jump |
| `/` | Search |
| `Ctrl+F` | Filter this folder as you type (Enter keeps the filter, Esc clears it) |
| `Shift+T` | Timeline |
| `Ctrl+L` | Edit path bar |
| `v` | Visual (range) mode |
| Drag files in from another app | Copies them into the folder under the pointer (outlined); `Shift` moves them. Undoable. On macOS and Linux they go to the current folder |
| Drag rows out of the window (Windows) | Drops them into other apps: a browser, an email, an editor, the desktop |
| `Ctrl+A`, Ctrl+click, Shift+click | Select all / toggle one / select a range; drag in empty space for a selection box (palette: "Select none", "Invert selection") |
| `m<x>` / `'<x>` | Set / jump to mark |
| `o` then `n` / `s` / `m` / `t` | Sort by name / size / date modified / type (again reverses, `r` reverses) |
| `Ctrl+H` | Show / hide hidden files (protected system files and file extensions: palette) |
| `Ctrl+Alt+←` / `Ctrl+Alt+→` | Wider / narrower preview (or drag the column lines; double-click resets) |
| `Esc` | Cancel / leave mode |

**Files**

| Key | Action |
|---|---|
| `y` / `Ctrl+C` | Copy (on Windows also to the system clipboard, so Explorer, Outlook or Teams can paste) |
| `x` / `Ctrl+X` | Cut |
| `p` / `Ctrl+V` | Paste (on Windows also files copied in other apps; a copied image or text becomes a new file) |
| `Ctrl+Shift+C` | Copy as path (palette: "Copy name") |
| `Delete` / `Shift+D` | Move to trash |
| `F2` | Rename in place (name selected without its extension; Tab / Shift+Tab apply and move on). With several items selected, bulk rename |
| `Ctrl+R` | Bulk rename |
| `Ctrl+Shift+N` | New folder |
| `Ctrl+Z` / `u` | Undo |
| `Ctrl+Shift+Z` / `Ctrl+Y` | Redo |
| `F5` | Refresh |

**Tabs, panes and workspaces**

| Key | Action |
|---|---|
| `Ctrl+N` / `Ctrl+Shift+W` | New tab / close tab |
| `Ctrl+Alt+W` | New window (at the current folder) |
| `Ctrl+Tab` / `Ctrl+Shift+Tab` | Next / previous tab |
| `Ctrl+\` / `Ctrl+Shift+\` | Split side by side / stacked |
| `Ctrl+W` | Close pane |
| `Ctrl+]` / `Ctrl+[` | Focus next / previous pane |
| `F7` / `F8` | Copy / move to the other pane |
| `Ctrl+Shift+S` | Save workspace |
| `Ctrl+1..9` | Restore workspace |

**Tools**

| Key | Action |
|---|---|
| `Ctrl+,` | Settings: language, keys, theme, accent color, index, previews, plugins and more, with search. Changes are written to the config files below, keeping your comments |
| `Ctrl+T` | Toggle terminal (focus it if it's open but unfocused) |
| `Shift+M` | Disk map (palette: "Disk map: what grew since last time" compares with a daily snapshot) |
| `Shift+S` | Toggle size bars |
| `Ctrl+D` | Toggle detail columns (size, % of parent, items, modified; they drop out as the column narrows) |
| `Ctrl+B` | Toggle the sidebar: pinned folders, Home and its usual folders, drives with usage bars, Recycle Bin. Drop rows on an entry to move or copy there |
| Palette: "Toggle toolbar" | Command bar for the mouse (New, Cut, Copy, Paste, Rename, Delete, Sort, View, Filter, More) plus back / forward / up in the path bar; tooltips show each shortcut. Bind it in `keys.toml` as `toggle_toolbar` |
| `Ctrl+Shift+B` | Pin or unpin the selected folder (or the current one) in the sidebar; right-click a pin to unpin it |
| Palette: "Eject drive" (Windows) | Moves panes and the terminal off the drive, then asks Windows to eject it, naming what refused if it fails. Also the eject button by removable drives in the sidebar, and `E` in the Drives popup. Ferrite also lets go of a drive when Windows' Safely Remove asks |
| Palette: "Mount disk image" (Windows) | Mounts the selected `.iso`, `.vhd` or `.vhdx` as a drive (opening one does the same); eject it from the Drives popup or the sidebar. In the Drives popup (`Shift+V`), `P` opens a drive's Windows properties (file system, capacity, BitLocker) and `F` the Windows Format dialog (never for the Windows drive). Plugging in a drive shows a notice you can click to open it |
| Right-click: "Always keep on this device" / "Free up space" (Windows) | For OneDrive and other cloud files. A cloud badge marks online-only files, a check marks kept ones. Ferrite never downloads an online-only file to preview or checksum it |
| Right-click or palette: "Share…" | The Windows share sheet (Nearby Share, Mail, apps) for the selection; elsewhere it copies the paths |
| Right-click or palette: "Send to…" | Desktop (create shortcut), Documents (copy), Compressed (zipped) folder, or a copy on each removable drive. All undoable |
| `Shift+L` | Largest files under this folder |
| `Shift+U` | Duplicate files under this folder (`Shift+K` keeps the selected copy and trashes the others) |
| `Shift+V` | Drives with free and used space (`Enter` opens, `A` disk map) |
| `Shift+B` | Recycle Bin (`Enter` restores, `Del` deletes for good after asking; palette: "Empty Recycle Bin…") |
| `Shift+C` | Clean up suggestions: build output, caches, temp files, old downloads (`Shift+X` trashes a whole group, with undo; add rules under `[cleanup]` in `config.toml`) |
| `Ctrl+Alt+N` | New text file (palette: "New…" for other types and shortcuts) |
| `Alt+Enter` | Properties: type, sizes (also on disk), contents, dates, opens with; R / H toggle read-only / hidden (undoable); W opens the Windows dialog |
| Right-click or palette: "Previous versions…" (Windows) | Older versions of the selected file or folder, from shadow copies (System Protection) and File History, with the changes since then for text files. `Enter` restores one (the current one goes to the Recycle Bin), `C` puts a copy next to it. Both can be undone, and neither needs admin rights |
| Right-click, `Shift+F10` | Context menu with Ferrite actions; on Windows, "Show more options" opens the full shell menu (Open with, Send to, Share, extension entries) |
| `F12` | Show frame times |
| `Ctrl+Shift+1` / `Ctrl+Shift+2` | Miller columns / details list (column headers sort on click). Each folder remembers its view; subfolders inherit it |
| `g` / `Ctrl+Shift+3` | Thumbnail grid (press again for columns). Thumbnails are decoded in the background and cached on disk; on Windows, videos, PDFs and Office files show the system's thumbnail; `hjkl` and hint labels work in the grid |
| Palette: "Toggle system file icons" | Windows: files show the system's icons (by type; programs and shortcuts their own), loaded in the background. Toggle back to Ferrite's themed icons; remembered in `ui.toml` |
| `Ctrl+Shift+G` | Group the list by type, date modified, size or kind (palette: "Group by: …") |
| `Ctrl+=` / `Ctrl+-` / `Ctrl+0` | Zoom the whole interface in, out, back to 100% (remembered) |

---

## Configuration

On first run, Ferrite writes default config files to its config folder:

| Platform | Config folder |
|---|---|
| Windows | `%APPDATA%\Ferrite\config` |
| macOS | `~/Library/Application Support/Ferrite` |
| Linux | `~/.config/ferrite` |

| File | What it does | Reloads |
|---|---|---|
| `theme.toml` | Every color token, as `"#RRGGBB"`; `preset = "high-contrast"` or `"light"` picks a built-in theme (WCAG AA contrast) | As soon as you save it |
| `keys.toml` | Every action and its key chords | As soon as you save it |
| `config.toml` | What to index, previews, copying, language, plugins | As soon as you save it (`single_instance` and `start_folder`: next start) |
| `plugins/*.lua` | Lua plugins | When any plugin file changes |
| `frecency.toml`, `workspaces.toml` | Saved state (written by Ferrite) | — |

If a file has a mistake, an error toast tells you, and the rest of the file
still applies.

### `theme.toml`

```toml
[colors]
ember = "#E8743B"      # accent: logo, current path, focus rings
selection = "#B7410E"  # selected row
teal = "#2F6F73"       # mode badge, chips, terminal border
```

Delete a line to go back to its default.

For the high-contrast or light theme, add `preset = "high-contrast"` (or
`"light"`) at the top and delete the `[colors]` lines; any that stay override
the preset. Both presets pass WCAG AA (4.5:1) for all text.

### Accessibility

- `Ctrl+=` / `Ctrl+-` / `Ctrl+0` zoom the whole interface (50% to 300%),
  remembered in `ui.toml`.
- Screen readers (through AccessKit) hear rows as name, type and git status
  ("notes.md, MD file, modified"), and the path bar, window buttons and
  toolbar buttons by name.
- When Windows' "Animation effects" setting is off, popups open without
  animating. `FERRITE_REDUCE_MOTION=1` forces this on any system.

### `keys.toml`

```toml
preset = "windows"        # or "vim": the keys that the list below changes
[keys]
search = ["/", "ctrl+f"]  # a list of chords
hint_jump = "g"           # or a single chord
visual_mode = []          # an empty list unbinds the action
```

Actions you don't list keep their default keys. Action ids are listed in the
generated file.

### `config.toml`

```toml
[index]
roots = ["D:/work", "E:/photos"]  # empty = your home folder
skip = ["node_modules", ".git"]   # folder names to leave out; no line = built-in list

[general]
start_folder = "D:/work"   # opened when Ferrite starts without a folder
single_instance = true     # starting Ferrite again opens a tab in the running one

[preview]
text_kb = 256              # how much of a text file is read
image_megapixels = 120     # larger images are not decoded
pdf_library = ""           # folder of the pdfium library

[log]
level = "info"             # error, warn, info, debug or trace

[plugins.example]
enabled = false            # don't run plugins/example.lua
```

By default the indexer skips `.git`, `node_modules`, `target`, `AppData` and other noisy
folders. Folder sizes for skipped folders are still measured on demand.

---

## Languages

Ferrite follows your system language when it has a translation for it, and
falls back to English otherwise. Bundled today: English, German (`de`) and
Spanish (`es`). Pick one in `config.toml`; the change applies right away:

```toml
[ui]
language = "de"   # or "auto" for the system language
```

Translations live in `assets/locales/<code>.toml`. To add one, copy
`en.toml`, translate the values (keep the keys and `{n}` placeholders), and
add the file to `LANGUAGES` in `crates/ferrite-ui/src/i18n.rs`. Missing keys
fall back to English, and a test checks that every key and placeholder in a
translation exists in the English file.

---

## Remote folders

SFTP servers and S3 buckets are behind a build feature, so the default build
stays small:

```sh
cargo run --release -p ferrite --features remote
```

Type `sftp://me@host` (port: `me@host:2222`, home folder: `me@host/~`) or
`s3://bucket/prefix` in the path bar, or pick "Connect to a server" in the
palette. Pin the folder to the sidebar or set a mark to come back. Listing,
previews, copy, move, rename, delete and undo work as on a local disk, also
between two servers.

- **Signing in.** SFTP tries ssh-agent, then `~/.ssh/id_ed25519`, `id_ecdsa`
  and `id_rsa`, then asks for a password. S3 uses the `AWS_*` variables or
  `~/.aws/credentials`, then asks for keys. What you type is kept in the
  system's password store, never in a config file.
- **Server keys** are checked against `~/.ssh/known_hosts`. Ferrite asks about
  a server it has not seen, and refuses one whose key has changed.
- **Deleting** moves items to a `.ferrite-trash` folder on the server (in your
  home folder, or at the top of the bucket). Undo brings them back; empty it
  yourself when you need the space.
- **Opening a file** opens a read-only copy from the temporary folder.
  Changes don't go back to the server.
- **Limits.** Aliases in `~/.ssh/config` are not read, and keys with a
  passphrase need ssh-agent. S3 has no rename, so renaming copies the data on
  the server and removes the original. Thumbnails, checksums, archives, properties, the
  disk map, git status and search don't work on servers.

For storage that speaks S3 but isn't Amazon (MinIO, R2, …):

```toml
[remote]
s3_endpoint = "https://minio.example.com"
s3_region = "us-east-1"
```

---

## Plugins

Plugins are Lua 5.4 files in the `plugins` folder of the config dir.
Ferrite ships an [example plugin](assets/plugins/example.lua). It previews
CSV/TSV files as an aligned table and adds two palette commands.

```lua
-- Show .log files with the newest lines first.
ferrite.previewer {
  name = "Log",
  extensions = { "log" },
  preview = function(path, text)       -- text: the first 256 KB of the file
    local lines = {}
    for line in text:gmatch("[^\r\n]+") do table.insert(lines, 1, line) end
    return lines                         -- or nil to use the built-in preview
  end,
}

-- A command in the palette (Ctrl+K).
ferrite.command {
  id = "count_selected",
  title = "Count selected items",
  run = function(ctx)                    -- ctx.dir, ctx.selected
    return #ctx.selected .. " selected" -- a string shows as a toast
    -- or: return { navigate = "/some/folder" }
  end,
}
```

Plugins run on their own thread, so they never freeze the UI. A call that
runs longer than 2 seconds is stopped. Errors show as toasts, and a broken
plugin doesn't affect the others.

Plugins get Lua's `string`, `table`, `math`, `utf8` and `coroutine`
libraries, but not `io` or `os`. Instead they use:

| Function | Does |
|---|---|
| `ferrite.fs.read(path [, max])` | Reads a file as text (1 MB by default, 16 MB at most) |
| `ferrite.fs.list(path)` | Lists a folder: `{ name, dir, size }` per entry |
| `ferrite.fs.exists(path)` | Whether the path exists |
| `ferrite.env(name)`, `ferrite.home` | An environment variable; your home folder |
| `ferrite.run { cmd, args, cwd, timeout }` | Starts a program directly (no shell, no console window) and returns `{ code, stdout, stderr, timed_out }`; it is killed when its timeout or the 2 s limit runs out |

Commands can also queue undoable file operations (`ferrite.copy`,
`ferrite.move`, `ferrite.trash`), read their own `[plugins.<name>]` settings
from `config.toml`, report progress, ask for a longer time limit, and show
only for matching files (also in the right-click menu). See
[`docs/plugins.md`](docs/plugins.md) for a tutorial and the full API.

**Trust:** plugins run with your rights: they can read any file you can and
start any program. Only install plugins you have read. If a call gets stuck
outside Lua (say, reading from a network share that stopped answering),
Ferrite gives up on it after 5 seconds, turns that plugin off until you save
its file again, and reloads the others.

---

## Architecture

Ferrite is a Cargo workspace. The core crates know nothing about the GUI, so
they can be tested headless.

```
ferrite/
├── app/                     eframe binary that wires everything together
├── assets/
│   ├── fonts/               Host Grotesk, DM Mono, Noto Sans Math subset (SIL OFL)
│   └── plugins/             the example plugin
└── crates/
    ├── ferrite-core/        file ops + undo log, rename, config, frecency,
    │                        pane layout, workspaces, treemap, config watcher
    ├── ferrite-index/       crawler, watcher, in-memory index, search,
    │                        folder sizes, git status
    ├── ferrite-preview/     previews: text/code, Markdown, image, archive, PDF
    ├── ferrite-plugins/     Lua plugin host
    ├── ferrite-remote/      SFTP and S3 (only with the `remote` feature)
    └── ferrite-ui/          egui widgets, theme, keymap, overlays, terminal
```

Design rules:
- **The UI thread never touches the disk.** Listing, previews, git status,
  sizes and file operations run on workers. The UI and workers exchange
  `Command` and `Event` messages.
- **Every slow job can be cancelled.** Moving the selection drops the old
  job.
- **Only visible rows are laid out.** The cost per frame doesn't depend on
  folder size.
- **Every file operation is an `Op` with an inverse,** so undo and redo work
  for everything.

**Built with:**
- `eframe`/`egui` (GUI) and `crossbeam-channel` (messages between threads);
- `rayon` (parallel walks and searches) and `notify` (file watching);
- `nucleo` (fuzzy matching) and `syntect` (syntax highlighting);
- `image`, `pulldown-cmark`, `zip`/`tar` and `pdfium-render` (previews);
- `gix` (git), `portable-pty` + `vt100` (terminal) and `mlua` (plugins);
- `russh` + `russh-sftp` (SFTP), `rusty-s3` + `ureq` (S3) and `keyring`
  (passwords), with the `remote` feature;
- `trash` (safe delete) and `serde` + `toml` (config).

---

## Development

Run these before sending a change:

```sh
cargo fmt
cargo clippy --all-targets -- -D warnings
cargo test
```

Useful extras:

```sh
# Frame-time benchmarks (must stay under 16 ms per frame)
cargo test --release -p ferrite-ui -- navigation_frame_budget frame_time_with_100k_rows nested_map_frame_time

# Search benchmark on 1M synthetic records
cargo test --release -p ferrite-index -- --ignored --nocapture

# Generate a 100,000-file folder to try out
cargo run -p ferrite-core --release --example gen_big_folder -- <dir>
```

Debug builds accept these environment variables for scripted checks:
- `FERRITE_ACTIONS=id,id`: run actions at startup;
- `FERRITE_INDEX_ROOT`: the folder to index;
- `FERRITE_CONFIG_DIR`: the config folder to use.

[`CLAUDE.md`](CLAUDE.md) is the design spec and project guide: colors,
layout, motion, features and the status of each build phase.

---

## Roadmap and known limitations

Open work is tracked in
[GitHub issues](https://github.com/akanil18/Ferrite/issues).

**Known limitations** ([`limitation`](https://github.com/akanil18/Ferrite/issues?q=is%3Aissue+is%3Aopen+label%3Alimitation)):
- On macOS, undo puts back items Ferrite moved to `~/.Trash` in the same
  session; items deleted from other volumes (or in an earlier run) need
  Finder's Put Back.
- On Linux, folder sizes outside the indexed folders update live only for
  changes at the top level of the open folder.
- Split panes are always 50/50 and can't be resized
  ([#7](https://github.com/akanil18/Ferrite/issues/7)).
- You can't select text in the terminal
  ([#8](https://github.com/akanil18/Ferrite/issues/8)).

**Planned features** ([`enhancement`](https://github.com/akanil18/Ferrite/issues?q=is%3Aissue+is%3Aopen+label%3Aenhancement)):
- open files with their default app;
- a copy/move conflict dialog with progress;
- marks that are saved between sessions;
- type-to-filter in the current folder;
- a thumbnail grid view;
- search inside file contents;
- comparing the folders in two panes;
- automatic checks on every push (CI) and release installers;
- a richer plugin API;
- sorting by name, size, date or type
  ([#30](https://github.com/akanil18/Ferrite/issues/30));
- back/forward history
  ([#31](https://github.com/akanil18/Ferrite/issues/31));
- browsing into archives and extracting them
  ([#32](https://github.com/akanil18/Ferrite/issues/32));
- find and replace, regex and numbering in bulk rename
  ([#33](https://github.com/akanil18/Ferrite/issues/33));
- colored tags
  ([#34](https://github.com/akanil18/Ferrite/issues/34));
- checksums
  ([#35](https://github.com/akanil18/Ferrite/issues/35));
- accessibility: zoom, high contrast and screen readers
  ([#38](https://github.com/akanil18/Ferrite/issues/38)).

**Robustness and speed**: what we learned from another Rust file manager,
[rustyfiles](https://github.com/gelenmedya/rustyfiles), tracked in
[#84](https://github.com/akanil18/Ferrite/issues/84). This covers live folder
updates, panic handling and a crash log, a saved index that takes little
memory, low-priority background work, fast Recycle Bin deletes, fuzzing, and published benchmarks.

**Replacing Windows File Explorer**
([`explorer-parity`](https://github.com/akanil18/Ferrite/issues?q=is%3Aissue+is%3Aopen+label%3Aexplorer-parity),
tracked in [#67](https://github.com/akanil18/Ferrite/issues/67)). The goal is
to make Ferrite the default file manager. That needs a right-click menu,
Open with, the system clipboard, drag and drop with other apps, a sidebar,
the Recycle Bin, Properties, view modes, real icons, OneDrive status and more.

**Storage analyzer** ([`storage`](https://github.com/akanil18/Ferrite/issues?q=is%3Aissue+is%3Aopen+label%3Astorage),
tracked in [#39](https://github.com/akanil18/Ferrite/issues/39)). The goal is
to match WizTree and go further:
- scanning as fast as WizTree, by reading the NTFS MFT, with the USN journal
  for live updates
  ([#66](https://github.com/akanil18/Ferrite/issues/66); the current slowness
  is [#43](https://github.com/akanil18/Ferrite/issues/43));
- a nested treemap colored by file type
  ([#21](https://github.com/akanil18/Ferrite/issues/21));
- a breakdown of space by file type
  ([#22](https://github.com/akanil18/Ferrite/issues/22));
- a list of the largest files
  ([#23](https://github.com/akanil18/Ferrite/issues/23));
- scanning a whole drive
  ([#24](https://github.com/akanil18/Ferrite/issues/24));
- detail columns
  ([#25](https://github.com/akanil18/Ferrite/issues/25));
- cleanup suggestions
  ([#26](https://github.com/akanil18/Ferrite/issues/26));
- a duplicate file finder
  ([#27](https://github.com/akanil18/Ferrite/issues/27));
- space history: what grew since last time
  ([#28](https://github.com/akanil18/Ferrite/issues/28));
- exporting results to CSV
  ([#29](https://github.com/akanil18/Ferrite/issues/29));
- a drives view
  ([#37](https://github.com/akanil18/Ferrite/issues/37)).

---

## License

Ferrite is dual-licensed under **MIT or Apache-2.0**, at your option. The
bundled fonts, Host Grotesk, DM Mono and a Noto Sans Math subset, are under the SIL Open Font License
(see [`assets/fonts`](assets/fonts)).
