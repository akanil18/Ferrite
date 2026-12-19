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
      local ok = pcall(function()
        local f = assert(io.open(path, "rb"))
        for _ in f:lines() do total = total + 1 end
        f:close()
      end)
      if ok then files = files + 1 end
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
    local home = os.getenv("USERPROFILE") or os.getenv("HOME")
    if home then return { navigate = home } end
    return "No home folder is set"
  end,
}
