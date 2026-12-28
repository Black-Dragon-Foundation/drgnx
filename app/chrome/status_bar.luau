-- The status bar: the approved look's `.status`. 24 px high, 8 px of room at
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
        ui.icon("git-branch", { width = 14, height = 14, colour = "muted" })
        ui.text(function() return s.branch end, { style = "small" })
      end)
    end)
    -- a window with no project shows only the hub
    ui.when(function() return not s.empty end, function(ui)
      seg(ui, { drop = 8 }, function(ui)
        -- a count of zero is grey. The key of the switch says which counts are not zero: a build reads the key, never a field
        ui.switch(function() return "-" .. (s.errors > 0 and "e" or "") .. (s.warnings > 0 and "w" or "") end, function(ui, key)
          local errors = key:find("e", 1, true) and "error" or "zero-count"
          local warnings = key:find("w", 1, true) and "warn" or "zero-count"
          ui.row({ gap = 5, center = true }, function(ui)
            ui.icon("circle-x", { width = 14, height = 14, colour = errors })
            ui.text(function() return tostring(s.errors) end, { style = "small", colour = errors })
            ui.icon("triangle-alert", { width = 14, height = 14, colour = warnings })
            ui.text(function() return tostring(s.warnings) end, { style = "small", colour = warnings })
          end)
        end)
      end)
    end)
    -- an open that has no answer yet (`app/src/open.rs`), with the word that ends the wait
    ui.when(function() return s.opening ~= "" end, function(ui)
      ui.row({ gap = 2, center = true }, function(ui)
        seg(ui, {}, function(ui)
          ui.icon("folder-open", { width = 14, height = 14, colour = "muted" })
          ui.text(function() return "Opening " .. s.opening .. "\u{2026}" end, { style = "small" })
        end)
        seg(ui, { press = "open.cancel", label = "Cancel the open" }, function(ui)
          ui.text("Cancel", { style = "small", colour = "fg" })
        end)
      end)
    end)
    ui.when(function() return s.tests ~= "" end, function(ui)
      seg(ui, { drop = 5 }, function(ui)
        ui.icon("circle-check", { width = 14, height = 14, colour = "ok" })
        ui.text(function() return s.tests end, { style = "small", colour = "ok" })
      end)
    end)
    ui.when(function() return s.jobs > 0 end, function(ui)
      seg(ui, { drop = 4 }, function(ui)
        ui.icon("layers", { width = 14, height = 14, colour = "muted" })
        ui.text(function() return s.jobs .. " jobs" end, { style = "small" })
      end)
    end)
    ui.spacer()
    ui.when(function() return s.unsaved ~= "" end, function(ui)
      seg(ui, { drop = 0 }, function(ui)
        ui.text(function() return s.unsaved end, { style = "small" })
      end)
    end)
    ui.when(function() return s.hub ~= "" end, function(ui)
      seg(ui, { drop = 3 }, function(ui)
        ui.icon("shield", { width = 14, height = 14, colour = "muted" })
        ui.text(function() return s.hub end, { style = "small" })
      end)
    end)
    ui.when(function() return s.index ~= "" end, function(ui)
      seg(ui, { drop = 2 }, function(ui)
        ui.icon("clock", { width = 14, height = 14, colour = "muted" })
        ui.text(function() return s.index end, { style = "small" })
      end)
    end)
    -- the file's own words, one segment each. While the file is read they keep their room (`hold`), so that no other
    -- part of the bar moves
    for _, name in ipairs({ "cursor", "indent", "encoding", "eol", "language" }) do
      ui.when(function() return s[name] ~= "" end, function(ui)
        ui.switch(function() return s.hold and "hold" or "shown" end, function(ui, key)
          seg(ui, { drop = name == "cursor" and 9 or 1, unseen = key == "hold" }, function(ui)
            ui.text(function() return s[name] end, { style = "small" })
          end)
        end)
      end)
    end
  end)
end)
