-- The status bar: the approved look's `.status` (docs/specs/drgnx/the-look/window-dark.html). 24 px high, 8 px of room at
-- each end, 2 px between the segments (20 px high, 6 px of room, radius 4). A segment with no text is not shown; the
-- ones at the right go first when the bar is narrow (the `drop` order).
local ui = require "drgnx.ui"

local function seg(ui, opts, body)
  opts.height = 20
  opts.center = true
  opts.gap = 5
  opts.pad = { x = 6 }
  opts.round = "r-chip"
  ui.row(opts, body)
end

local function tone(s)
  if s.hub_tone == "ok" then return "ok" end
  if s.hub_tone == "warn" then return "warn" end
  if s.hub_tone == "error" then return "error" end
  return "muted"
end

ui.present("StatusBar", function(ui, s)
  ui.row({ height = 24, center = true, gap = 2, pad = { x = 8 }, role = "status", label = "Status bar" }, function(ui)
    ui.when(function() return s.branch ~= "" end, function(ui)
      seg(ui, { drop = 7, press = "status.branch" }, function(ui)
        ui.icon("git-branch", { colour = "muted" })
        ui.text(function() return s.branch end, { style = "subtle", colour = "muted" })
      end)
    end)
    seg(ui, { drop = 8 }, function(ui)
      ui.icon("circle-x", { colour = "error" })
      ui.text(function() return tostring(s.errors) end, { style = "subtle", colour = "error" })
      ui.icon("triangle-alert", { colour = "warn" })
      ui.text(function() return tostring(s.warnings) end, { style = "subtle", colour = "warn" })
    end)
    ui.when(function() return s.tests ~= "" end, function(ui)
      seg(ui, { drop = 5 }, function(ui)
        ui.icon("circle-check", { colour = "ok" })
        ui.text(function() return s.tests end, { style = "subtle", colour = "ok" })
      end)
    end)
    ui.when(function() return s.jobs > 0 end, function(ui)
      seg(ui, { drop = 4 }, function(ui)
        ui.icon("layers", { colour = "muted" })
        ui.text(function() return s.jobs .. " jobs" end, { style = "subtle", colour = "muted" })
      end)
    end)
    ui.spacer()
    ui.when(function() return s.hub ~= "" end, function(ui)
      seg(ui, { drop = 3 }, function(ui)
        ui.icon("shield", { colour = "muted" })
        ui.text(function() return s.hub end, { style = "subtle", colour = "muted" })
      end)
    end)
    ui.when(function() return s.index ~= "" end, function(ui)
      seg(ui, { drop = 2 }, function(ui)
        ui.icon("clock", { colour = "muted" })
        ui.text(function() return s.index end, { style = "subtle", colour = "muted" })
      end)
    end)
    ui.when(function() return s.cursor ~= "" end, function(ui)
      seg(ui, { drop = 9 }, function(ui)
        ui.text(function() return s.cursor end, { style = "subtle", colour = "muted" })
      end)
    end)
    ui.when(function() return s.indent ~= "" end, function(ui)
      seg(ui, { drop = 1 }, function(ui)
        ui.text(function() return s.indent .. "  " .. s.encoding .. "  " .. s.eol .. "  " .. s.language end,
                { style = "subtle", colour = "muted" })
      end)
    end)
  end)
end)
