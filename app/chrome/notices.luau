-- The notices: a notice is a card (the approved look's `.notice`: radius 10, the raised surface and the popup's shadow):
-- the icon of its level, its title (and `×N` when it came again), its text under it, and a close button. The `notices`
-- document shows the newest three as a stack at the lower right of the editor; it is a polite live region, so a screen
-- reader says a new one without taking the focus. The rows come from the one store, `tidindi::Notices`, through the app's
-- window of it (`NoticeRow`).
local ui = require "drgnx.ui"

local function tone(level)
  if level == "error" then return "error" end
  if level == "warning" then return "warn" end
  return "info"
end

local function icon_of(level)
  if level == "error" then return "circle-x" end
  if level == "warning" then return "triangle-alert" end
  return "info"
end

ui.present("NoticeRow", function(ui, n)
  ui.card({ level = "overlay", round = "r-card", width = 340, pad = { x = 12, y = 10 }, role = "alert",
            label = "Notice" }, function(ui)
    ui.row({ gap = 10 }, function(ui)
      ui.switch(function() return n.level end, function(ui, level)
        ui.icon(icon_of(level), { colour = tone(level) })
      end)
      ui.column({ gap = 2, width = "fill" }, function(ui)
        ui.row({ gap = 6, center = true }, function(ui)
          ui.text(function() return n.title ~= "" and n.title or n.source end,
                  { style = "strong", colour = "fg", cut = true })
          ui.when(function() return n.count > 1 end, function(ui)
            ui.text(function() return "×" .. n.count end, { style = "subtle", colour = "muted" })
          end)
        end)
        -- the second line is the look's `.tx .s`: 12 px, the kit's `small`
        ui.text(function() return n.text end, { style = "small", colour = "subtle", wrap = true })
        -- a path has one row: it is cut in the middle, so that its last name shows
        ui.when(function() return n.file ~= "" end, function(ui)
          ui.row({ width = "fill" }, function(ui)
            ui.text(function() return n.folder end, { style = "small", colour = "subtle", cut = true })
            ui.text(function() return n.file end, { style = "small", colour = "subtle" })
          end)
        end)
        -- what the user can do about it, under the words; a button that only shows more is a quiet one
        ui.switch(function() return n.action .. "\n" .. n.action_label .. "\n" .. n.later end, function(ui, key)
          local action, words, later = table.unpack(string.split(key, "\n"))
          if words ~= "" then
            ui.row({ gap = 6, pad = { top = 6 } }, function(ui)
              ui.button("notices.act", n, { small = true, quiet = action == "file.show-kept", words = words })
              if later ~= "" then
                ui.button("notices.dismiss", n, { small = true, quiet = true, words = later })
              end
            end)
          end
        end)
      end)
      ui.icon_button("x", "Dismiss", "notices.dismiss", n,
                     { width = 24, height = 24, flat = true, colour = "subtle", glyph = 14 })
    end)
  end)
end)

ui.doc("notices", function(ui, toasts)
  ui.column({ role = "status", label = "Notices", gap = 8, height = "fill" }, function(ui)
    -- the newest ones stand at the lower edge
    ui.spacer()
    ui.each(toasts, function(ui, n) ui.show(n) end)
  end)
end)
