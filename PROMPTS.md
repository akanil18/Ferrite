# Ferrite: prompts to give Claude Code, phase by phase

Put `CLAUDE.md` in the root of an empty project folder first. Then paste these prompts into Claude Code one at a time. Wait for each phase to build and run, and try it yourself, before pasting the next.

---

## Phase 0: Setup

```
Read CLAUDE.md fully. Set up the Cargo workspace exactly as in section 3
(ferrite-core, ferrite-index, ferrite-preview, ferrite-ui, app). Add eframe/egui,
download the Host Grotesk and DM Mono fonts (both SIL OFL) into assets/fonts and
load them in egui. Create ferrite-ui/src/theme.rs with every color token from
section 4. Show an empty window styled with the theme: title bar with the logo
mark and "Ferrite", path bar, empty body, status bar. Make sure cargo build,
clippy and test all pass. Then stop and tell me how to run it.
```

## Phase 1: Core explorer

```
Build Phase 1 from CLAUDE.md: Miller columns + preview pane.
- Three columns (parent, current, child) and a preview pane, sized and styled as in
  section 4 (52 px rows, rounded selection pill, folder/file icon colors).
- Directory listing runs on a background worker and streams results to the UI by
  message. The UI never touches std::fs.
- Use ScrollArea::show_rows so only visible rows render. Test with a folder of
  100,000 files (write a small script/test that generates one) and keep 60 fps.
- j/k/h/l and arrows navigate; the breadcrumb updates; status bar shows item count.
- Plain text preview of the selected file, loaded off-thread and cancelled when
  the selection changes.
Add unit tests for the listing/sorting logic. Update the Status section when done.
```

## Phase 2: Keyboard layer

```
Build Phase 2 from CLAUDE.md:
1. Command palette (Ctrl+K): popup styled as in section 4, fuzzy search with nucleo
   over a registry of every action; each row shows its shortcut.
2. Hint-mode jump (f): 1–2 letter labels in ember pills on every visible row,
   generated from home-row keys; typing jumps, Esc cancels. Unit-test the label
   generator.
3. Editable path bar (Ctrl+L or click): text field with ghost-text completion and
   a dropdown; Tab completes.
4. Vim modes: NORMAL/VISUAL badge in the title bar, v + j/k range selection,
   m<x> sets a mark, '<x> jumps to it.
Put all keybindings in one keymap module that later reads keys.toml.
```

## Phase 3: File operations, undo, bulk rename

```
Build Phase 3 from CLAUDE.md:
- An Operation type for copy, move, rename and delete (delete uses the trash
  crate). Every operation records its inverse in an undo log; Ctrl+Z / Ctrl+Shift+Z
  undo and redo, with a toast at the bottom of the window.
- Drag and drop between columns.
- Bulk rename (Ctrl+R): selected names open in an editable text buffer in the
  preview area, one per line, with multi-cursor editing. :w or Ctrl+S validates
  (no empty names, no collisions, same line count) and applies as one undoable
  operation.
Unit-test the undo log and rename validation thoroughly, including failure cases.
```

## Phase 4: Index, search, frecency, timeline

```
Build Phase 4 from CLAUDE.md:
- ferrite-index: a parallel crawler (jwalk) builds an in-memory index of the home
  folder (configurable roots), kept live with notify. Store name, path, size,
  modified time, is_dir.
- Search (/): popup that fuzzy-matches the index as you type, highlights the
  match in peach, shows a live result count, and supports filter chips
  ext:, size:>, size:<, modified:<Nd. Unit-test the filter parser.
- Frecency jump (z): record folder visits; rank by visits and recency; show a
  usage bar and visit count per result.
- Timeline view (a tab): recently modified files across all roots, grouped into
  Today / Yesterday / This week.
Measure and print search latency in debug builds; aim for under 10 ms per
keystroke on 1M entries.
```

## Phase 5: Rich previews

```
Build Phase 5 from CLAUDE.md in ferrite-preview, all off-thread and cancellable:
- Code with syntect highlighting (colors mapped to the theme).
- Images: decode and downscale off-thread, cache textures, show resolution and
  file size.
- Archives (zip, tar, tar.gz): list contents with sizes, without extracting.
- PDF first page via pdfium-render behind a cargo feature "pdf"; show a clear
  message if pdfium is not installed.
- Markdown rendered as formatted text.
Keep a small LRU cache so flipping back and forth is instant.
```

## Phase 6: Panes, tabs, workspaces, terminal

```
Build Phase 6 from CLAUDE.md:
- Tabs in the title bar, and tiling panes (Ctrl+\ to split, each pane with its
  own path); drag files between panes.
- Workspaces: save the current tabs + panes layout under a name; Ctrl+1..9
  restores. Persist to the config dir.
- Embedded terminal (Ctrl+T) with egui_term in a bottom panel with a teal top
  border. Its working directory follows the explorer, and cd in the terminal
  moves the explorer.
```

## Phase 7: Git badges, size bars, disk map

```
Build Phase 7 from CLAUDE.md:
- Git status via gix, computed off-thread: M / A / ignored badges on rows
  (colors from section 4), and branch + ahead count in the path bar.
- Folder sizes computed in the background from the index; inline size bars
  behind rows (width = share of parent).
- Disk map view: a squarified treemap of the current folder, painted with egui's
  painter, colored blocks with name and size, updating live when files change.
  Unit-test the treemap layout and size aggregation.
```

## Phase 8: Config, plugins, polish

```
Build Phase 8 from CLAUDE.md:
- theme.toml and keys.toml in the user config dir, created with defaults on first
  run and hot-reloaded on change.
- Lua plugins via mlua: a plugin can register a previewer for file extensions and
  register palette commands. Include one example plugin.
- Performance pass: profile with puffin (or tracing), make sure no frame exceeds
  16 ms during navigation, and fix anything that blocks the UI thread.
- Polish: popup fade/scale animations, focus rings, empty states, error toasts.
Then do a full review of the codebase against CLAUDE.md and list anything missing.
```

---

## Tips while working with Claude Code

- If something breaks, paste the exact error and say: "Fix this without changing unrelated code."
- If a screen doesn't match the design, take a screenshot, attach it, and say which part differs from CLAUDE.md section 4.
- Ask for a plan first on big phases: "Plan Phase 4 before writing code." Approve or adjust, then let it build.
- Keep CLAUDE.md up to date. When you change a decision (for example iced instead of egui), edit it there first.
