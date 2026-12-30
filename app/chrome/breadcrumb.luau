-- The breadcrumb: the approved look's `.crumbs`: 26 px high, 14 px of room at each end, 12 px text, the folders in the
-- subtle colour, and the last part (the file's name, or the symbol the caret is in) in the muted one. Each part of the
-- path has a tag, `crumb:1` for the first folder and so on, and `crumb` for the file: the menu of a part is about its path.
local ui = require "drgnx.ui"

ui.present("Crumbs", function(ui, c)
  -- no row when there is no document path (the start page shows alone). A file at the project's root has no folders. The
  -- folders are the key of a switch around the row: a condition inside a row makes a column
  local function crumbs(ui, path)
    ui.row({ height = 26, center = true, gap = 6, pad = { x = 14 }, label = "Breadcrumb" }, function(ui)
      if path ~= "" then
        for i, folder in ipairs(string.split(path, " › ")) do
          ui.text(folder, { style = "small", colour = "subtle", tag = "crumb:" .. i })
          ui.text("›", { style = "small", colour = "subtle" })
        end
      end
      ui.text(function() return c.name end, { style = "small", colour = "muted", tag = "crumb" })
      ui.when(function() return c.symbol ~= "" end, function(ui)
        ui.text("›", { style = "small", colour = "subtle" })
        ui.text(function() return c.symbol end, { style = "small", colour = "muted" })
      end)
      -- the text takes no edit: said here before the first key
      ui.when(function() return c.fixed end, function(ui)
        ui.row({ height = 20, center = true, pad = { x = 7 }, round = "r-chip", fill = "control", ring = "current",
                 colour = "muted", role = "status" }, function(ui)
          ui.text("Read only", { style = "small", colour = "muted" })
        end)
      end)
    end)
  end
  ui.when(function() return c.name ~= "" end, function(ui)
    ui.switch(function() return c.path end, crumbs)
  end)
end)
