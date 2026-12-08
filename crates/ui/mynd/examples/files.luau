-- The file list (spec §5.3): a filter field, a count, and every match in the File presentation.
local ui = require "drgnx.ui"

ui.present("File", function(ui, f)
  ui.text(function() return f.name end)
end, { default = "file.open", "file.rename" })

ui.doc("files", function(ui, all)
  local s = ui.state { query = "" }
  local shown = ui.match(all, "name", function() return s.query end)
  ui.heading(function() return #shown .. " of " .. #all .. " files" end)
  ui.input(s, "query", { hint = "Filter files" })
  ui.list(shown, function(ui, f)
    ui.show(f)
  end)
end)
