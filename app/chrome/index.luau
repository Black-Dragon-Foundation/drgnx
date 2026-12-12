-- The index's state and its controls: what the open project's index is doing, why it waits when it does, and the buttons
-- that fit its state (pause, resume, stop, delete). `c` is the `Controls` model that the app keeps from the hub's typed
-- state; a button runs its command, and `index.delete` still asks before it deletes anything.
-- Its look is the approved `search-draft.html` (docs/specs/drgnx/the-look/): the state is an in-place line (`.inplace`: a
-- tinted box, radius r-btn, an icon and 12.5 px text), a warn line with the pause icon for a reason to wait, an info line
-- with the clock for the detail. It holds no place: the Search view embeds it above its results with
-- `ui.embed("index", controls)`.
local ui = require "drgnx.ui"

-- One in-place line: the tint and the icon's colour name the level.
local function inplace(ui, tone, icon, text)
  ui.row({ center = true, gap = 8, pad = { x = 9, y = 7 }, fill = tone .. "-tint", ring = "tint-ring", round = "r-btn" }, function(ui)
    ui.icon(icon, { colour = tone })
    ui.text(text, { style = "subtle", colour = "fg" })
  end)
end

ui.doc("index", function(ui, c)
  ui.column({ gap = 4, pad = { x = 6, y = 2 }, label = "Index" }, function(ui)
    ui.when(function() return c.state == "none" end, function(ui)
      inplace(ui, "info", "info", "The index has not been read yet.")
    end)
    ui.when(function() return c.state ~= "none" end, function(ui)
      ui.row({ center = true, gap = 8, role = "status", pad = { x = 8, y = 2 } }, function(ui)
        ui.text(function() return "Index " .. c.state end, { style = "strong" })
        ui.text(function() return c.files .. " files, " .. c.chunks .. " chunks" end, { style = "subtle", colour = "muted" })
      end)
      ui.when(function() return c.reason ~= "" end, function(ui)
        inplace(ui, "warn", "pause", function() return c.reason end)
      end)
      ui.when(function() return c.detail ~= "" end, function(ui)
        inplace(ui, "info", "clock", function() return c.detail end)
      end)
      ui.row({ gap = 6, pad = { x = 6, y = 2 } }, function(ui)
        ui.when(function() return c.can_pause end, function(ui) ui.button("index.pause", c) end)
        ui.when(function() return c.can_resume end, function(ui) ui.button("index.resume", c) end)
        ui.when(function() return c.can_stop end, function(ui) ui.button("index.stop", c) end)
        ui.when(function() return c.can_delete end, function(ui) ui.button("index.delete", c) end)
      end)
    end)
  end)
end)
