-- The start page, built to the approved `welcome-draft.html` (docs/specs/drgnx/the-look/): a card 720 px wide with the
-- name (20 px, strong), one line under it, and two columns: Recent (the project's recent folders, each row a `Recent`,
-- which has a presentation of its own and opens on a click) and Start (the actions to get into a project). `s` is the
-- `Start` model that the app keeps; the page holds no place: the view that shows it embeds it with
-- `ui.embed("welcome", s)`. Opening a folder is local, so the page works with no hub.
local ui = require "drgnx.ui"

-- A section line: 11.5 px, subtle, strong.
local function section(ui, title)
  ui.row({ pad = { x = 8, y = 4 } }, function(ui)
    ui.text(title, { style = "subtle", colour = "subtle" })
  end)
end

ui.doc("welcome", function(ui, s)
  ui.when(function() return s.shown end, function(ui)
    ui.card({ level = "raised", width = 720, pad = { x = 40, y = 36 }, gap = 14, label = "Welcome" }, function(ui)
      ui.text("drgnx", { style = "strong" })
      ui.text("Open a project to start.", { colour = "muted" })
      ui.row({ gap = 28 }, function(ui)
        ui.column({ gap = 2, width = 300 }, function(ui)
          ui.when(function() return s.has_recent end, function(ui)
            section(ui, "Recent")
            ui.list(ui.field(s, "recent"), function(ui, r) ui.show(r) end)
          end)
        end)
        ui.column({ gap = 2, width = 300 }, function(ui)
          section(ui, "Start")
          ui.button("project.open", s)
          ui.button("welcome.dismiss", s)
        end)
      end)
    end)
  end)
end)
