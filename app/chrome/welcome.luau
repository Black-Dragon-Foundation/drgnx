-- The start page, built to the approved `welcome-draft.html` (docs/specs/drgnx/the-look/): a block 720 px wide (the
-- editor card is the card) with the
-- name (20 px, strong), one line under it, and two columns: Recent (the project's recent folders, each row a `Recent`,
-- which has a presentation of its own and opens on a click) and Start (the actions to get into a project). `s` is the
-- `Start` model that the app keeps. It shows only while the window has no project: the window's centre embeds it with
-- `ui.embed("welcome", start)` then (`window.luau`). Opening a folder is local, so the page works with no hub.
local ui = require "drgnx.ui"

-- A section line: 11.5 px, subtle, strong.
local function section(ui, title)
  ui.row({ pad = { x = 8, y = 4 } }, function(ui)
    ui.text(title, { style = "subtle", colour = "subtle" })
  end)
end

ui.doc("welcome", function(ui, s)
  ui.when(function() return s.shown end, function(ui)
    ui.column({ width = 720, pad = { x = 40, y = 36 }, gap = 14, label = "Welcome" }, function(ui)
      ui.text("drgnx", { style = "strong" })
      ui.text("Open a project to start.", { colour = "muted" })
      ui.row({ gap = 28 }, function(ui)
        ui.column({ gap = 2, width = 300 }, function(ui)
          ui.when(function() return s.has_recent end, function(ui)
            section(ui, "Recent")
            ui.each(ui.field(s, "recent"), function(ui, r) ui.show(r) end)
          end)
        end)
        ui.column({ gap = 2, width = 300 }, function(ui)
          section(ui, "Start")
          ui.button("file.open-folder", s)
        end)
      end)
      -- the one status line at the foot: a hub that is away says why, with what needs it (the draft's `.inplace.warn`)
      ui.when(function() return s.away ~= "" end, function(ui)
        ui.row({ center = true, gap = 8, pad = { x = 9, y = 7 }, fill = "warn-tint", round = "r-btn" }, function(ui)
          ui.icon("unplug", { colour = "warn" })
          ui.text(function() return "Hub not connected: " .. s.away .. ". Search, agents and the index need it; files open without it." end,
                  { style = "subtle", colour = "fg" })
        end)
      end)
    end)
  end)
end)
