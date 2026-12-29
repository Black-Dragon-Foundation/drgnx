-- The breadcrumb: the approved look's `.crumbs`: 26 px high, 14 px of room at each end, 12 px text, the folders in the
-- subtle colour, and the last part (the file's name, or the symbol the caret is in) in the muted one.
local ui = require "drgnx.ui"

ui.present("Crumbs", function(ui, c)
  -- no row when there is no document path (the start page shows alone). A file at the project's root has no folders,
  -- and no chevron before its name: each case is a row of its own, because a condition inside a row makes a column.
  local function crumbs(ui, folders)
    ui.row({ height = 26, center = true, gap = 6, pad = { x = 14 }, label = "Breadcrumb" }, function(ui)
      if folders then
        ui.text(function() return c.path end, { style = "small", colour = "subtle" })
        ui.text("›", { style = "small", colour = "subtle" })
      end
      ui.text(function() return c.name end, { style = "small", colour = "muted" })
      ui.when(function() return c.symbol ~= "" end, function(ui)
        ui.text("›", { style = "small", colour = "subtle" })
        ui.text(function() return c.symbol end, { style = "small", colour = "muted" })
      end)
    end)
  end
  ui.when(function() return c.name ~= "" and c.path ~= "" end, function(ui) crumbs(ui, true) end)
  ui.when(function() return c.name ~= "" and c.path == "" end, function(ui) crumbs(ui, false) end)
end)
