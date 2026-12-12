-- The palette and quick open (docs/guide/palette.md): an overlay card with a field and a list. `p` is the `Palette` model
-- that the app keeps: its `mode` says which list shows, the commands (every one the registry lists, in the order the app
-- sets: the recent ones, then by name) or the project's files. The field and the list are one group: the focus stays in the
-- field while Up and Down move the list's selection and Enter runs the selected row (mynd's rule, the same for every list
-- with a field). The query filters natively: `ui.match` runs in Rust, so 10,000 commands cost no Luau.
local ui = require "drgnx.ui"

ui.doc("palette", function(ui, p)
  local q = ui.state({ query = "" })
  ui.card({ level = "overlay", width = "fill", height = "fill", label = "Palette" }, function(ui)
    ui.column({ width = "fill", gap = 4, pad = 8 }, function(ui)
      ui.row({ width = "fill", center = true, gap = 8, pad = { x = 10, y = 6 }, fill = "panel", ring = "border",
               round = "r-btn" }, function(ui)
        ui.icon("search", { colour = "subtle" })
        ui.input(q, "query", { width = "fill", group = "palette", autofocus = true, label = "Type to filter",
                               hint = "Type a command, or part of a file's name" })
      end)
      ui.when(function() return p.mode == "commands" end, function(ui)
        ui.list(ui.match(ui.field(p, "commands"), "title", function() return q.query end),
                function(ui, c) ui.show(c) end, { group = "palette", max_rows = 9 })
      end)
      ui.when(function() return p.mode == "files" end, function(ui)
        ui.list(ui.match(ui.field(p, "files"), "name", function() return q.query end),
                function(ui, f) ui.show(f) end, { group = "palette", max_rows = 9 })
      end)
    end)
  end)
end)
