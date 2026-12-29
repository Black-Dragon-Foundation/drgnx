-- The title row: the approved look's `.titlebar`. 38 px high, 14 px of room
-- before and 8 px after, 10 px between the parts: the project, the branch, the search box (440 px, centred between the
-- two runs, left out when its room would not hold), the needs-you and agents chips, the window's buttons.
-- A part that does not fit goes in the order of its `drop` (the lowest first); the project and the buttons stay.
local ui = require "drgnx.ui"

local function chip(ui, opts, body)
  opts.height = 20
  opts.center = true
  opts.gap = 5
  opts.pad = { x = 7 }
  opts.round = opts.round or "r-chip"
  opts.ring = "current" -- the look's high-contrast hairline in the chip's own colour (`colour`)
  ui.row(opts, body)
end

ui.present("TitleRow", function(ui, t)
  ui.row({ height = 38, center = true, gap = 10, pad = { left = 14, right = 8 }, role = "toolbar",
           label = "Title row" }, function(ui)
    ui.row({ center = true, gap = 8 }, function(ui)
      ui.row({ width = 18, height = 18, fill = "accent", gradient = "a5", round = "r-btn" }, function() end)
      ui.row({ center = true, gap = 5 }, function(ui)
        ui.text(function() return t.project end, { style = "strong" })
        ui.when(function() return t.window ~= "" end, function(ui)
          ui.text(function() return t.window end, { colour = "subtle" })
        end)
      end)
    end)
    ui.when(function() return t.branch ~= "" end, function(ui)
      chip(ui, { fill = "control", colour = "muted", drop = 4 }, function(ui)
        ui.icon("git-branch", { colour = "muted" })
        ui.text(function() return t.branch end, { style = "subtle", colour = "muted" })
        ui.when(function() return t.ahead > 0 end, function(ui)
          ui.text(function() return "↑" .. t.ahead end, { style = "subtle", colour = "subtle" })
        end)
      end)
    end)
    ui.spacer()
    ui.row({ width = 440, height = 26, center = true, gap = 8, pad = { x = 10 }, fill = "panel", ring = "border",
             round = "r-btn", drop = 3, label = "Search files, commands, symbols", press = "palette.quick-open" }, function(ui)
      ui.icon("search", { colour = "subtle" })
      ui.text("Search files, commands, symbols", { colour = "subtle" })
      ui.spacer()
      ui.when(function() return t.quick_open_key ~= "" end, function(ui)
        ui.keycap(function() return t.quick_open_key end)
      end)
    end)
    ui.spacer()
    ui.when(function() return t.needs_you > 0 end, function(ui)
      chip(ui, { fill = "attention-tint", colour = "attention", round = "r-card", drop = 6, role = "status" }, function(ui)
        ui.text(function() return "● " .. t.needs_you .. (t.needs_you == 1 and " needs you" or " need you") end,
                { style = "subtle", colour = "attention-fg" })
      end)
    end)
    ui.when(function() return t.agents > 0 end, function(ui)
      chip(ui, { fill = "accent-tint", colour = "accent", round = "r-card", drop = 5 }, function(ui)
        ui.icon("bot", { colour = "accent" })
        ui.text(function() return t.agents .. " agents" end, { style = "subtle", colour = "accent" })
      end)
    end)
    ui.row({ gap = 4, role = "group", label = "Window" }, function(ui)
      ui.icon_button("minus", "Minimise", "window.minimise", t, { width = 26, height = 26, flat = true, colour = "muted" })
      ui.icon_button("square", "Maximise", "window.maximise", t,
                     { width = 26, height = 26, flat = true, colour = "muted", glyph = 12 })
      ui.icon_button("x", "Close", "window.close", t, { width = 26, height = 26, flat = true, colour = "muted" })
    end)
  end)
end)
