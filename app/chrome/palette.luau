-- The palette and quick open (docs/guide/palette.md): an overlay card with a field and a list. `p` is the `Palette` model
-- that the app keeps: its `mode` says which list shows, the commands (every one the registry lists, in the order the app
-- sets: the recent ones, then by name) or the project's files. The field and the list are one group: the focus stays in the
-- field while Up and Down move the list's selection and Enter runs the selected row (mynd's rule, the same for every list
-- with a field). The query filters natively: `ui.match` runs in Rust, so 10,000 commands cost no Luau.
local ui = require "drgnx.ui"

ui.doc("palette", function(ui, p)
  local q = ui.state({ query = "" })
  ui.card({ level = "overlay", width = "fill", height = "fit", label = "Palette" }, function(ui)
    ui.column({ width = "fill", gap = 4, pad = 8 }, function(ui)
      ui.row({ width = "fill", center = true, gap = 8, pad = { x = 6, y = 4 } }, function(ui)
        ui.icon("search", { colour = "subtle" })
        ui.input(q, "query", { width = "fill", group = "palette", autofocus = true, label = "Type to filter",
                               hint = "Type a command, or part of a file's name", plain = true })
      end)
      -- the field has no box of its own: a line parts it from the list
      ui.row({ width = "fill", height = 1, fill = "border" }, function() end)
      -- LIST's rows, and a line of words when nothing matches
      -- it takes the UI of the build that calls it: the UI of the column here ends before a conditional block builds
      local function listed(ui, list)
        ui.list(list, function(ui, it) ui.show(it) end, { group = "palette", max_rows = 9 })
        ui.when(function() return #list == 0 end, function(ui)
          ui.row({ pad = { x = 6, y = 4 } }, function(ui) ui.text("No match", { colour = "muted" }) end)
        end)
      end
      ui.when(function() return p.mode == "commands" end, function(ui)
        listed(ui, ui.match(ui.field(p, "commands"), "title", function() return q.query end, "place"))
      end)
      ui.when(function() return p.mode == "files" end, function(ui)
        -- the hub's rows are ranked for the text already; the Explorer's files are filtered here
        local held = function() if p.held then return q.query end return "" end
        local list = ui.match(ui.field(p, "files"), "name", held, "place")
        ui.list(list, function(ui, it) ui.show(it) end, { group = "palette", max_rows = 9 })
        ui.when(function() return p.note ~= "" or #list == 0 end, function(ui)
          ui.row({ pad = { x = 6, y = 4 } }, function(ui)
            ui.text(function() if p.note ~= "" then return p.note end return "No match" end, { colour = "muted" })
          end)
        end)
      end)
    end)
  end)
end)
