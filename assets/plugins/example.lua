-- Example Ferrite plugin. Files in the `plugins` folder of Ferrite's config
-- dir are loaded at startup and again whenever one of them is saved.
--
--   ferrite.previewer { name, extensions, preview = function(path, text) }
--       `text` is the start of the file (up to 256 KB). Return a list of
--       lines to show, or nil to leave the file to Ferrite's own previews.
--
--   ferrite.command { id, title, run = function(ctx) }
--       Shows up in the command palette (Ctrl+K). `ctx.dir` is the current
--       folder, `ctx.selected` the selected paths. Return a string to show it
--       as a toast, or { navigate = "path" } to open a folder.
--
-- Plugins get Lua's string, table, math, utf8 and coroutine libraries, but
-- not io or os. Instead:
--
--   ferrite.fs.read(path [, max_bytes])  -> text, or nil and an error
--                                           (1 MB by default, 16 MB at most)
--   ferrite.fs.list(path)                -> { {name, dir, size}, ... }, or nil
--                                           and an error
--   ferrite.fs.exists(path)              -> true or false
--   ferrite.env(name)                    -> an environment variable, or nil
--   ferrite.home                         -> your home folder
--   ferrite.run { cmd = "git", args = { "status" }, cwd = dir, timeout = 1 }
--       -> { code, stdout, stderr, timed_out }. Starts the program directly
--       (no shell) and without a console window; it is killed when the
--       timeout or the call's 2 s limit runs out.
--
-- Commands may also take `when = { extensions = { "png" } }` (show only for
-- matching selections, also in the right-click menu) and `timeout = 30`
-- (seconds), and call ferrite.copy / ferrite.move / ferrite.trash (undoable,
-- run after the command returns), ferrite.progress(fraction, text) and
-- ferrite.settings() ([plugins.example] in config.toml). See docs/plugins.md.
--
-- Trust: plugins run with your rights. ferrite.fs and ferrite.run can read
-- any file you can and start any program, so only install plugins you have
-- read. A call that runs too long is stopped; one stuck outside Lua (for
-- instance reading from a network share that stopped answering) turns its
-- plugin off until you save its file again.

-- CSV / TSV files as an aligned table.
ferrite.previewer {
  name = "Table",
  extensions = { "csv", "tsv" },
  preview = function(path, text)
    local sep = path:lower():match("%.tsv$") and "\t" or ","
    local rows, widths = {}, {}
    for line in text:gmatch("[^\r\n]+") do
      local cells = {}
      for cell in (line .. sep):gmatch("(.-)" .. sep) do
        cells[#cells + 1] = cell
        widths[#cells] = math.max(widths[#cells] or 0, #cell)
      end
      rows[#rows + 1] = cells
      if #rows >= 500 then break end
    end
    local out = {}
    for i, cells in ipairs(rows) do
      local parts = {}
      for j, cell in ipairs(cells) do
        parts[j] = cell .. string.rep(" ", widths[j] - #cell)
      end
      out[#out + 1] = table.concat(parts, "  │  ")
      if i == 1 then
        local rule = {}
        for j = 1, #widths do rule[j] = string.rep("─", widths[j]) end
        out[#out + 1] = table.concat(rule, "──┼──")
      end
    end
    return out
  end,
}

-- Counts the lines of the selected files.
ferrite.command {
  id = "count_lines",
  title = "Count lines in selected files",
  run = function(ctx)
    local total, files = 0, 0
    for _, path in ipairs(ctx.selected) do
      local text = ferrite.fs.read(path, 16 * 1024 * 1024)
      if text then
        files = files + 1
        for _ in text:gmatch("[^\n]*\n") do total = total + 1 end
        if #text > 0 and text:sub(-1) ~= "\n" then total = total + 1 end
      end
    end
    return string.format("%d line%s in %d file%s",
      total, total == 1 and "" or "s", files, files == 1 and "" or "s")
  end,
}

-- Opens the home folder.
ferrite.command {
  id = "go_home",
  title = "Go to my home folder",
  run = function(ctx)
    local home = ferrite.home
    if home then return { navigate = home } end
    return "No home folder is set"
  end,
}
