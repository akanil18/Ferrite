# Ferrite: project guide for Claude Code

Ferrite is a fast, keyboard-first desktop file explorer written in Rust. This file is the source of truth for what we are building and how. Read it fully before starting any task, and keep it updated when decisions change.

## 1. Goals (in priority order)

1. **Instant feel.** Every keypress responds within one frame (16 ms). The UI thread never waits on the disk.
2. **Keyboard-first, mouse-friendly.** Every action is reachable from the keyboard and from the command palette.
3. **Looks exactly like the design** in section 4 (warm-dark theme, rust accents).
4. Cross-platform: Windows, Linux and macOS. Windows-only speedups (the NTFS MFT index) are optional extras behind a feature flag.

## 2. Tech stack

| Concern | Choice | Notes |
|---|---|---|
| GUI | `eframe` / `egui` | Immediate mode, easy custom painting, `ScrollArea::show_rows` for virtualized lists |
| Async / background work | `std::thread` + `crossbeam-channel` (or `tokio` if needed) | UI sends commands, workers send results back as messages |
| Directory walking | our own on `rayon` (`ferrite_index::crawl`) | Never walk on the UI thread. `jwalk` returned results in strict order, so one slow folder held back a whole-drive scan |
| File watching | `notify` | Keeps listings, index and disk map live |
| Fuzzy matching | `nucleo` | For the palette, search and frecency jump |
| Syntax highlighting | `syntect` | Code previews |
| Images | `image` + `egui_extras` image loaders | Decode and resize thumbnails off-thread, cache them |
| Archives | `zip`, `tar`, `flate2` | Preview contents without extracting |
| PDF | `pdfium-render` | Optional feature, needs the pdfium library; first page preview only |
| Embedded terminal | `portable-pty` + `vt100`, painted by us | Bottom panel that follows the current folder. `egui_term` was the plan but needs egui 0.31 |
| Git | `gix` (pure Rust) | Status badges and branch name, computed off-thread |
| Safe delete | `trash` | Deleting moves files to the system trash |
| Config | `serde` + `toml` + `directories` + `notify` | `theme.toml`, `keys.toml`, `config.toml` in the user config dir; theme and keys hot-reload |
| Frecency / history | a small `serde` file (`frecency.toml`) | Visit counts plus last-visit time |
| Plugins | `mlua` (Lua 5.4, vendored: needs a C compiler at build time) | Custom previewers and commands, in `ferrite-plugins` |
| Remote folders | `russh` + `russh-sftp`, `rusty-s3` + `ureq`, `keyring` | `ferrite-remote`, behind the app's `remote` feature. TLS and SSH use `ring`: aws-lc-rs needs CMake |
| Profiling | built-in frame monitor (`ferrite-ui/src/perf.rs`, F12) | `puffin_egui` needs an older egui |
| Fonts | Host Grotesk (UI) and DM Mono (paths, code, keys) | Both are SIL OFL; bundle the .ttf files in `assets/fonts/` |

Check each crate's current version and API on crates.io/docs.rs before adding it. Do not guess APIs.

## 3. Architecture

Cargo workspace:

```
ferrite/
  Cargo.toml            (workspace)
  crates/
    ferrite-core/       file ops, undo log, paths, config, frecency (no GUI deps)
    ferrite-index/      crawler, watcher, in-memory index, search, disk usage sizes
    ferrite-preview/    preview workers: text/code, image, archive, pdf
    ferrite-plugins/    Lua plugin host (own thread): previewers and palette commands
    ferrite-remote/     SFTP and S3 backends for ferrite_core::remote (optional)
    ferrite-ui/         egui widgets, theme, layout, keymap, overlays
  app/                  eframe binary that wires everything together
  assets/fonts/
```

Rules:
- The core crates know nothing about egui, so they can be unit-tested headless.
- UI ↔ workers talk only through message enums (`Command`, `Event`). No shared locks held on the UI thread.
- Every slow job (listing, preview, git status, size calculation) is cancellable. When the selection changes, cancel the old job.
- Lists render only the visible rows. A folder with 100,000 entries must open and scroll smoothly.
- File operations (copy, move, rename, delete) go through one `Operation` type that records an inverse, so undo/redo works for all of them.
- Batches run through `ferrite_core::ops::Runner`. Data is copied only by `ferrite_core::copy` (parallel except on seek-penalty disks; progress, pause and cancel through `copy::Control`). Batches that copy data write a journal (`ferrite_core::journal`, `journal/` in the data dir) before touching anything; one left behind by a crash is offered for resume or rollback at the next start. Benchmark: `cargo run -p ferrite-core --release --example copy_bench -- <empty dir>`.

## 4. Design spec (match this exactly)

### Colors

| Token | Hex | Used for |
|---|---|---|
| `bg_app` | `#140F0C` | Area behind the window |
| `panel` | `#1C1714` | Main window body, columns |
| `bar` | `#231C18` | Title bar, tab strip, path bar |
| `status` | `#211A16` | Status bar |
| `sunk` | `#181310` | Preview pane, editors, rename buffer |
| `popup` | `#2A221D` | Command palette, search, popups |
| `text` | `#EFE8DC` | Primary text |
| `text_dim` | `#EFE8DC` at 60–75% opacity | Paths, sizes, hints |
| `selection` | `#B7410E` | Selected row background, palette highlight |
| `ember` | `#E8743B` | Accent: logo, current path segment, hint labels, carets, focus rings |
| `teal` | `#2F6F73` | Mode badge (NORMAL), filter chips, marks, terminal border |
| `folder` | `#C9A15A` | Folder icon |
| `file` | `#7FA9A4` | File icon |
| `success` | `#8FD19E` | "Ready", renamed, git branch, terminal prompt user |
| `peach` | `#F0915C` | Search match highlight, code keywords |
| `git_modified` | `#D9A441` | `M` badge |
| `git_ignored` | `#7A6E64` | Ignored files (also drawn at 45% opacity) |
| `map_*` | see `theme.rs` | Disk map file categories: images, video, audio, documents, archives, programs, code, other |

Dividers: white at 6–8% opacity, 1 px. Size bars behind rows: `ember` at 13% (stronger, up to ~38%, in disk mode).

### Type
- UI: Host Grotesk, rows 15–16 px (scaled for the window), title 14 px bold.
- Mono (paths, code, key hints, status bar): DM Mono.

### Layout (default window)
- **Title bar** (58 px): logo mark (rounded square in `ember` with a darker `selection` bottom edge), "Ferrite", then tabs as rounded pills (active tab tinted `ember` 22%). Right side: mode badge (NORMAL in teal, VISUAL in rust).
- **Path bar** (54 px): breadcrumb `~ / projects / ferrite / src` in DM Mono, last segment in `ember`. Clicking it turns it into a text box with tab completion (section 5.5).
- **Body**: three Miller columns, each ~310 px wide, then a preview pane filling the rest (`sunk` background).
  - Row: 52 px tall, icon + name, rounded 8 px selection pill in `selection` color.
  - Optional size bar drawn behind each row (rounded, ember at low opacity, width = share of the parent's size).
- **Status bar** (46 px): item count and context hints, DM Mono, dim.
- Corners: window 18 px, popups 20 px, rows and chips 8–10 px. Popups have a large soft shadow and a faint ember glow.

### Motion
- Transitions 100–150 ms ease-out. Selection moves instantly (≤100 ms ease). Nothing blocks input during animation.
- Popups fade and scale in from 96% to 100%.

## 5. Features and acceptance criteria

1. **Miller columns + live preview.** `j/k` or arrows move, `l`/Enter opens, `h`/Backspace goes up. Preview updates without blocking.
2. **Instant large folders.** Opening 100,000 files shows the first rows immediately (streaming in), and scrolling stays at 60 fps. Target: first paint under 50 ms.
3. **Command palette** (`Ctrl+K`). Fuzzy-search every action, each showing its shortcut. Typing "comp" finds "Compress to zip".
4. **Hint-mode jump** (`f`). Every visible row gets a 1–2 letter label (keys from the home row: a s d f j k l). Typing the label jumps there; Esc cancels.
5. **Frecency jump** (`z` or `Ctrl+P`). Type part of a folder name; results are ranked by visit count and recency, with a small usage bar and visit count.
6. **Editable path bar.** Click or `Ctrl+L`: becomes a text field with ghost-text completion and a dropdown; Tab completes.
7. **Search** (`/`). Searches the whole indexed drive as you type, highlights matches, and supports filter chips: `ext:pdf`, `size:>1mb`, `modified:<7d`. Shows the result count live.
8. **Previews:** code with syntax highlighting, images (with resolution and size), archive contents without extracting, first page of PDFs, plus plain text and Markdown.
9. **Bulk rename** (`Ctrl+R`). Selected names open as editable text, one per line, with multi-cursor editing. `:w` (or Ctrl+S) applies; validate for collisions before renaming.
10. **Vim-style modes and marks.** NORMAL / VISUAL mode badge, `v` + `j/k` selects ranges, `m<letter>` sets a mark, `'<letter>` jumps to it.
11. **Undo / redo** (`Ctrl+Z` / `Ctrl+Shift+Z`) for move, copy, rename, delete (via trash), with a toast ("Undone: voice-lab is back in projects").
12. **Tiling panes.** Split vertically or horizontally, each pane with its own path. Drag files between panes or use dual-pane copy/move.
13. **Embedded terminal** (`Ctrl+T`). Bottom panel; its working directory follows the explorer, and `cd` in the terminal moves the explorer.
14. **Git badges.** `M`, `A`, ignored (dimmed) badges on files and folders; branch and ahead/behind count in the path bar.
15. **Size bars + disk map.** Inline size bars behind rows, and a treemap view of the current folder that updates live as files change.
16. **Timeline view.** Recently modified files from all folders, grouped into Today / Yesterday / This week.
17. **Workspaces.** Save the current tabs and panes as a named workspace; restore with `Ctrl+1..9`.
18. **Config files + plugins.** `theme.toml` and `keys.toml` in the config dir, hot-reloaded. Lua plugins can add previewers and commands (last phase).

### Default keymap

| Key | Action |
|---|---|
| `j` / `k`, arrows | Move down / up |
| `h` / `l`, Backspace / Enter | Parent / open |
| `f` | Hint-mode jump |
| `z` | Frecency jump |
| `/` | Search |
| `Ctrl+K` | Command palette |
| `Ctrl+L` | Edit path bar |
| `Ctrl+R` | Bulk rename |
| `v` | Visual mode |
| `m<x>` / `'<x>` | Set / jump to mark |
| `Ctrl+Z` / `Ctrl+Shift+Z` | Undo / redo |
| `Ctrl+T` | Toggle terminal |
| `Ctrl+\` | Split pane |
| `Space` | Toggle preview |
| `Ctrl+1..9` | Restore workspace |

All of these must be overridable in `keys.toml`.

## 6. How to work in this repo

- Work in the phases listed in `PROMPTS.md`, one phase at a time. Don't start the next phase until the current one builds, passes tests and runs.
- Before each phase, write a short plan; after it, update the "Status" section below.
- Run `cargo fmt`, `cargo clippy --all-targets -- -D warnings` and `cargo test` before calling anything done.
- Write unit tests for core logic (undo log, rename validation, frecency ranking, filter parsing, hint label generation, size aggregation).
- Never block the UI thread on I/O. If you are about to call `std::fs` from UI code, move it to a worker.
- Never delete user files permanently; use the `trash` crate.
- Keep functions small, and keep the theme in one place (`ferrite-ui/src/theme.rs`) so colors are never hardcoded elsewhere.
- Commit after each working milestone with a clear message.

## 7. Status

- [x] Phase 0: Workspace setup (eframe/egui pinned to 0.35, the newest release that supports Rust 1.92; frameless window with custom chrome)
- [x] Phase 1: Core explorer (columns, preview, virtualized lists, theme). 100k-file folder: first rows after ~16 ms (release), ~0.2 ms CPU per frame. Test folder: `cargo run -p ferrite-core --release --example gen_big_folder -- <dir>`
- [x] Phase 2: Keyboard layer (palette, hints, path bar, vim modes, marks). Debug builds accept `FERRITE_ACTIONS=id,id` to run actions at startup (for scripted checks).
- [x] Phase 3: File operations + undo/redo + bulk rename. All ops (copy, move, rename, trash, new folder, zip) run as one transaction on a worker and roll back on failure; undo restores from the system trash (on macOS Ferrite moves items into `~/.Trash` itself, `ferrite_core::named_trash`, and puts back what it moved this session). Copy/cut/paste use an internal file clipboard (`y`/`x`/`p` or Ctrl+C/X/V); drag rows onto a folder to move (Ctrl to copy).
- [x] Phase 4: Index + search + frecency + timeline. The index service thread crawls home (skipping `.git`, `node_modules`, `target`, `AppData`, ...) and follows changes with notify. Search on 1M synthetic records: 4-10 ms per keystroke (release, `cargo test -p ferrite-index --release -- --ignored --nocapture`). The index is a set of parallel arrays (18 bytes per entry plus each distinct name once; paths are built on demand), saved to `index.bin` in the data dir (after a crawl, then at most every 10 minutes). The next start answers from it at once and, on Windows, lists only the folders the NTFS change journal names (`ferrite_core::change_journal`, no admin rights needed); elsewhere it crawls again in the background. Frecency is saved to `frecency.toml` in the config dir. Timeline opens as a tab (`Shift+T`). Debug builds accept `FERRITE_INDEX_ROOT` and `FERRITE_CONFIG_DIR` overrides.
- [x] Phase 5: Rich previews. Code is highlighted by syntect (pure-Rust `regex-fancy` engine) into token kinds that `theme::token_color` maps onto the palette. Images decode off-thread and are downscaled to 1600 px; zip/tar/tar.gz are listed without extracting; Markdown renders via pulldown-cmark (added for this). PDF needs `cargo run -p ferrite --features pdf` plus the pdfium library next to the executable; without it the pane explains what is missing. A 32-entry LRU keeps previews and textures.
- [x] Phase 6: Panes, tabs, workspaces, terminal. Panes are a split tree (`ferrite_core::layout::Node`); only the focused pane lives in `FerriteApp::explorer`, the rest wait in `panes`. File jobs, path completion and saves run on app-level workers. Extra keys: Ctrl+N / Ctrl+Shift+W / Ctrl+Tab (tabs), Ctrl+W, Ctrl+] / Ctrl+[ (panes), F7 / F8 (copy / move to the other pane), Ctrl+Shift+S (save workspace to `workspaces.toml`). The terminal answers DSR queries (ConPTY waits for them) and learns the shell's folder from OSC 7, which the PowerShell prompt and bash `PROMPT_COMMAND` emit.
- [x] Phase 7: Git badges, size bars, disk map. Git status comes from gix (pure Rust, no C toolchain) on a worker: M / A badges, ignored rows at 45%, branch and ahead/behind in the path bar; refreshed after file ops and every 10 s. Folder sizes come from the index service (folders the crawler skips, and folders outside the indexed roots, are walked on a helper thread) and are re-requested when the index reports changes; walked folders are watched by the service and measured again after changes settle. Shift+S toggles size bars; Shift+M opens the disk map (squarified treemap, `ferrite_core::treemap`). The map is nested: the index service answers `Request::Tree` with a pruned `ferrite_core::size_tree::Node`, a worker lays it out (`Command::LayOutMap`), and `ferrite-ui/src/nested_map.rs` paints it as one cached mesh (200k files: under 3 ms per frame at 2200x1200). The one-level map stays for Changes mode and until the tree arrives. "Analyze drive…" (or `A` in Drives) scans a whole drive into a second `Index` with nothing skipped (`ferrite_index::scan`); while it exists it answers sizes, types, largest files and trees for that drive and follows changes (not on Linux, where watching a whole drive needs too many watches). Closing the map stops an unfinished scan. Finished scans are saved (`scan-<hash>.bin` next to `index.bin`) and catch up from the change journal (`ferrite_index::catch_up`). With the `mft` feature (on by default, Windows, NTFS) Shift+Enter scans as administrator: a second copy of Ferrite, started through UAC, reads the file table (`ferrite_index::mft`, read only, any `Read + Seek`) and sends the index back through a named pipe (`ferrite_index::admin_scan`); if that fails the folders are walked. CI compares it with a walk on a virtual NTFS drive. Search uses a finished scan that covers all indexed roots.
- [x] Phase 8: Config hot-reload, plugins, polish, performance pass. First run writes `theme.toml` (every color token; the palette is runtime state behind `theme::ember()` and friends), `keys.toml` (every action, plus `plugin.<id>` chords) and `config.toml` (`[index] roots`; a change re-crawls while the old index keeps answering) plus `plugins/example.lua` (CSV/TSV table previewer, "Count lines", "Go to my home folder"). A notify watcher reads changed files off the UI thread; plugins reload when any file in `plugins/` changes. Lua runs on its own thread with a 2 s limit per call. Release frame times: 100k-row column 0.4 ms avg / 1.2 ms worst; whole-app navigation 0.3 ms avg / 3.6 ms worst (`cargo test --release -p ferrite-ui -- navigation_frame_budget frame_time_with_100k_rows`). Terminal output is parsed at most 512 KB per frame.
- Remote folders (after the phases): `ferrite_core::remote` parses `sftp://` and `s3://` paths and routes listing, `Op`s and previews to a `Backend`; `ferrite-remote` implements it and is installed by the app (`--features remote`). Remote paths are plain `PathBuf`s: check `remote::is_remote` before handing one to `std::fs`, the system or the index, and `Action::works_remotely` for actions that can't. Names come from the server, so never join one that `remote::list` would leave out. Tests use `remote::testing::serve`, an in-process SSH server and a small S3 server.
- [x] Settings window (`Ctrl+,`, issue #80): `ferrite-ui/src/settings_view.rs` draws rows, `app/settings_glue.rs` lists them from live state and turns each change into a comment-keeping edit of the TOML files (`ferrite_core::config_edit`, toml_edit), applied at once and saved by the ordered saver thread.
