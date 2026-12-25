# Writing Ferrite plugins

Plugins are Lua 5.4 files in the `plugins` folder of Ferrite's config folder
(see the README for where that is). Ferrite loads every `*.lua` file there at
startup and again whenever one of them is saved. A broken plugin shows an
error toast and doesn't stop the others.

This page is a tutorial (a plugin built step by step) followed by the API
reference. [`assets/plugins/example.lua`](../assets/plugins/example.lua) is a
complete working plugin: Ferrite writes it to your plugins folder on first
run.

## Tutorial: "Move screenshots"

We'll write a command that moves the selected images into a folder chosen in
`config.toml`, reports its progress and can be undone with Ctrl+Z.

1. Create `plugins/screenshots.lua` and add a command:

   ```lua
   ferrite.command {
     id = "move_screenshots",
     title = "Move screenshots to my archive",
     run = function(ctx)
       return #ctx.selected .. " selected"
     end,
   }
   ```

   Save it, press Ctrl+K and type "screenshots": the command is there. A
   string returned from `run` is shown as a toast.

2. Show it only for images, and in the right-click menu. A `when` table
   limits a command to selections where every item matches; such commands
   also appear in the right-click menu:

   ```lua
     when = { extensions = { "png", "jpg" } },
   ```

3. Read the destination from `config.toml`. Every plugin has a settings
   table named after its file:

   ```toml
   [plugins.screenshots]
   dest = 'C:\Users\me\Pictures\Archive'
   ```

   `ferrite.settings()` returns it as a Lua table (`{ dest = "..." }`).
   Changing `config.toml` takes effect on the next call, without a restart.
   `enabled = false` in that table turns the plugin off (also a switch in
   Settings, `Ctrl+,`).

4. Move the files. `ferrite.move`, `ferrite.copy` and `ferrite.trash` don't
   touch the disk themselves: they queue the operation, and when `run`
   returns Ferrite performs it like its own file operations (name clashes
   ask what to do, and Ctrl+Z undoes it). If `run` fails, nothing queued
   happens.

   ```lua
     run = function(ctx)
       local dest = ferrite.settings().dest
       if not dest then return "Set [plugins.screenshots] dest in config.toml" end
       for i, path in ipairs(ctx.selected) do
         ferrite.progress(i / #ctx.selected, "Checking " .. path)
         ferrite.move(path, dest)
       end
       return "Moving " .. #ctx.selected .. " screenshots"
     end,
   ```

5. Long work: a call is stopped after 2 seconds unless the command asks for
   more with `timeout = <seconds>` (at most 300). `ferrite.progress` keeps a
   toast up to date while it runs.

## Reference

### Registering

| Function | Does |
|---|---|
| `ferrite.command { id, title, run, when?, timeout? }` | Adds a palette command. `run(ctx)` gets `ctx.dir` (the current folder) and `ctx.selected` (the selected paths). Return a string (a toast), `{ toast = "..." }`, `{ navigate = "folder" }`, or nothing. |
| `ferrite.previewer { name?, extensions, preview }` | Previews files with these extensions. `preview(path, text)` gets the first 256 KB as `text` and returns a list of lines (or one string), or `nil` to leave the file to Ferrite. |

`when` fields: `extensions` (a list, case and dots ignored), `folders`
(true to match folders), `files` (defaults to true unless only folders were
asked for). Commands with `when` are left out of the palette when the
selection doesn't match, and are added to the right-click menu when it does.

Keys: bind a command in `keys.toml` as `plugin.<id> = ["ctrl+alt+m"]`.

### In commands

| Function | Does |
|---|---|
| `ferrite.copy(paths, dest_folder)` | Queues a copy (`paths` is one path or a list) |
| `ferrite.move(paths, dest_folder)` | Queues a move |
| `ferrite.trash(paths)` | Queues moving to the trash |
| `ferrite.progress(fraction, text)` / `ferrite.progress(text)` | Updates a progress toast (`fraction` from 0 to 1) |

The queued operations run in order after `run` returns, as one undoable
step each. They are not allowed in previewers.

### Anywhere

| Function | Does |
|---|---|
| `ferrite.settings()` | This plugin's `[plugins.<file name>]` table from `config.toml` (empty if none) |
| `ferrite.fs.read(path [, max])` | Reads a file as text (1 MB by default, 16 MB at most); `nil, error` on failure |
| `ferrite.fs.list(path)` | Lists a folder: `{ name, dir, size }` per entry; `nil, error` on failure |
| `ferrite.fs.exists(path)` | Whether the path exists |
| `ferrite.env(name)`, `ferrite.home` | An environment variable; your home folder |
| `ferrite.run { cmd, args, cwd, timeout }` | Starts a program directly (no shell, no console window); returns `{ code, stdout, stderr, timed_out }`. It is killed when its timeout or the call's time limit runs out. |
| `ferrite.version` | Ferrite's version |

Plugins get Lua's `string`, `table`, `math`, `utf8` and `coroutine`
libraries, not `io`, `os`, `dofile` or `loadfile`.

## Limits and trust

- Plugins run on their own thread, so they never freeze the window. A call
  is stopped after 2 seconds (or its command's `timeout`).
- A call stuck outside Lua (a read from a network share that stopped
  answering) is abandoned a few seconds after its limit: that plugin is
  turned off until its file is saved again, and the others are reloaded.
- Plugins run with your rights: they can read any file you can and start
  any program. Only install plugins you have read.
