-- The notices: a notice is a card (the approved look's popup: radius 8, a ring and a soft shadow) with its title (and `×N`
-- when it came again) in its level's colour, and its text. The `notices` document shows the newest three as a stack of
-- toasts at the window's top right; it is a polite live region, so a screen reader says a new one without taking the
-- focus. The rows come from the one store, `tidindi::Notices`, through the app's window of it (`NoticeRow`).
local ui = require "drgnx.ui"

local function tone(level)
  if level == "error" then return "error" end
  if level == "warning" then return "warn" end
  if level == "info" then return "info" end
  return "fg"
end

ui.present("NoticeRow", function(ui, n)
  ui.card({ level = "overlay", width = 360, pad = 10, gap = 4, role = "alert", label = "Notice" }, function(ui)
    ui.row({ gap = 6, center = true }, function(ui)
      ui.text(function() return n.title ~= "" and n.title or n.source end,
              { style = "strong", colour = tone(ui.field(n, "level")) })
      ui.when(function() return n.count > 1 end, function(ui)
        ui.text(function() return "×" .. n.count end, { style = "subtle", colour = "muted" })
      end)
    end)
    ui.text(function() return n.text end, { style = "subtle", colour = "muted" })
  end)
end)

ui.doc("notices", function(ui, toasts)
  ui.column({ role = "status", label = "Notices", gap = 8 }, function(ui)
    ui.each(toasts, function(ui, n) ui.show(n) end)
  end)
end)
