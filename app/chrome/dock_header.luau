-- A dock's header: the approved look's `.ph`: 34 px high, 12 px of room before the title and 8 after, the title in the
-- foreground colour and strong. It shows no button: a dock has no menu yet, and a button that does nothing is not shown.
local ui = require "drgnx.ui"

ui.present("DockHeader", function(ui, h)
  ui.row({ height = 34, center = true, gap = 6, pad = { left = 12, right = 8 }, role = "heading",
           label = "Dock header" }, function(ui)
    ui.text(function() return h.title end, { style = "strong" })
  end)
end)
