-- A group's tab strip: the approved look's `.tabs` (34 px high, 6 px of room at each end, 2 px between the tabs). A tab
-- is 30 px high and sits on the strip's lower edge; the active one has the editor's surface, a preview tab's name is
-- italic until it is kept, and a tab with unsaved changes has a dot where the close button is. The strip is built again
-- when its tabs, their names, marks or the active tab change (the key below), so what it reads at build time is current.
local ui = require "drgnx.ui"

local function tab(ui, t, on)
  local opts = { height = 30, center = true, gap = 7, pad = { left = 10, right = 8 }, round = "r-btn",
                 press = "tab.activate", arg = t }
  if on then opts.fill = "editor" end
  local style = "muted"
  if on then style = "normal" end
  if ui.field(t, "preview") then style = "italic" end
  ui.row(opts, function(ui)
    ui.text(function() return t.title end, { style = style, colour = on and "fg" or "muted" })
    if ui.field(t, "dirty") then
      ui.row({ width = 7, height = 7, fill = "muted", round = "r-chip" }, function() end)
    elseif on then
      ui.icon_button("x", "Close", "tab.close", t, { width = 18, height = 18, flat = true, colour = "subtle" })
    else
      -- the room of the close button, so that a tab keeps its width when it is the one that shows
      ui.row({ width = 18, height = 18 }, function() end)
    end
  end)
end

ui.present("Group", function(ui, g)
  local key = function()
    local k = tostring(g.active)
    for i = 1, #g.tabs do
      local t = g.tabs[i]
      k = k .. ";" .. t.id .. ":" .. t.title .. ":" .. tostring(t.preview) .. ":" .. tostring(t.dirty)
    end
    return k
  end
  -- the strip has no fill of its own: a card's surface is the panel colour (`Level::Raised`) in every theme, and a square
  -- fill over it would cover the card's rounded top corners (the kit has one radius a block, no corner by corner)
  -- a group with no tab has no strip (the start page shows alone in an empty window)
  ui.when(function() return #g.tabs > 0 end, function(ui)
    ui.row({ height = 34, gap = 2, pad = { x = 6 }, role = "toolbar", label = "Tabs" }, function(ui)
      ui.switch(key, function(ui)
        local active = ui.field(g, "active")
        local tabs = ui.items(ui.field(g, "tabs"))
        ui.row({ gap = 2 }, function(ui)
          for _, t in ipairs(tabs) do
            ui.column({ pad = { top = 4 } }, function(ui)
              tab(ui, t, active ~= nil and ui.field(t, "id") == active)
            end)
          end
        end)
      end)
    end)
  end)
end)
