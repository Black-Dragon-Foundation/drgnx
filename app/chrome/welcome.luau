-- The start page: shown while no file is open and it was not dismissed. The project's recent folders are rows that open
-- on a click (each row is a `Recent`, which has a presentation of its own), and a button dismisses the page. `s` is the
-- `Start` model that the app keeps; it holds no place: the view that shows the page embeds it with `ui.embed("welcome", s)`.
-- Opening a folder is local, so the page works with no hub.
local ui = require "drgnx.ui"

ui.doc("welcome", function(ui, s)
  ui.when(function() return s.shown end, function(ui)
    ui.column({ gap = 12, pad = { x = 24, y = 20 }, label = "Welcome" }, function(ui)
      ui.text("Welcome to drgnx", { style = "strong" })
      ui.text("Open a folder to start.", { colour = "muted" })
      ui.when(function() return s.has_recent end, function(ui)
        ui.text("Recent projects", { style = "subtle", colour = "subtle" })
        ui.list(ui.field(s, "recent"), function(ui, r) ui.show(r) end)
      end)
      ui.button("welcome.dismiss", s)
    end)
  end)
end)
