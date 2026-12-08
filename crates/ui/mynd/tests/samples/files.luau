-- The file list (spec §5.3), as samples/docs.rs's `files`.
local ui = require "drgnx.ui"

ui.present("File", function(ui, f)
  ui.text(function() return f.name end)
end, { default = "file.open", "file.rename" })

ui.doc("files", function(ui, all)
  local s = ui.state { query = "" }
  local shown = ui.match(all, "name", function() return s.query end)
  ui.row(function(ui)
    ui.input(s, "query", { hint = "Filter" })
    ui.text(function() return #shown .. " of " .. #all .. " files" end, { role = "status" })
  end)
  ui.list(shown, function(ui, f)
    ui.show(f)
    ui.text(function() return f.dir end, { style = "muted" })
  end)
end)
