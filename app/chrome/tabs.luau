-- A group's tab strip: the approved look's `.tabs` (34 px high, 6 px of room at each end, 2 px between the tabs). A tab
-- is 30 px high and sits on the strip's lower edge; the active one has the editor's surface, a preview tab's name is
-- italic until it is kept. Each tab keeps the room of its close button, which shows on the active tab and on the tab under
-- the pointer or the keys; a tab with unsaved changes has a dot there. A tab is at most 260 px
-- wide, and in a strip that is too narrow for its tabs each has an equal part: the name is cut, the button is not. The
-- strip is built again when its tabs, their names, marks or the active tab change (the key below), so what it reads at
-- build time is current.
local ui = require "drgnx.ui"

local function tab(ui, t, on, last)
  local opts = { height = 30, center = true, gap = 7, pad = { left = 10, right = 8 }, round_top = 7,
                 press = "tab.activate", arg = t }
  if on then
    opts.fill = "editor"
    opts.ring = "border-subtle"
  end
  -- the group worked in last says so with a line on its current tab (a window with two groups or more)
  if on and last then opts.mark_top = "accent" end
  local style = "muted"
  if on then style = "normal" end
  if ui.field(t, "preview") then style = "italic" end
  local gone = ui.field(t, "gone")
  local icon = ui.field(t, "icon")
  ui.row(opts, function(ui)
    if on and icon ~= "" then
      ui.icon(icon, { width = 14, height = 14, colour = "fg" })
    end
    ui.text(function() return t.title end,
            { style = style, colour = on and "fg" or "muted", struck = gone, cut = true })
    local dirty = ui.field(t, "dirty")
    -- the close button: on the tab that shows, and on another while the pointer is on that tab. A file that is not
    -- saved has a dot there until then. A tab keeps its width in each state
    ui.icon_button("x", "Close", "tab.close", t,
                   { width = 18, height = 18, flat = true, colour = "subtle", glyph = 14, rest_dot = dirty,
                     rest_hidden = not on and not dirty })
  end)
end

ui.present("Group", function(ui, g)
  local key = function()
    local k = tostring(g.active) .. ":" .. tostring(g.marked)
    for i = 1, #g.tabs do
      local t = g.tabs[i]
      k = k .. ";" .. t.id .. ":" .. t.title .. ":" .. tostring(t.preview) .. ":" .. tostring(t.dirty)
        .. ":" .. t.icon .. ":" .. tostring(t.gone)
    end
    return k
  end
  -- the strip is the look's `.tabs`: the panel's surface under the card's round upper corners, with a hairline below it
  -- that the active tab covers
  -- a group with no tab has no strip (the start page shows alone in an empty window)
  ui.when(function() return #g.tabs > 0 end, function(ui)
    ui.row({ height = 34, gap = 2, pad = { x = 6 }, fill = "panel", round_top = 10, rule_below = "border-subtle",
             role = "toolbar", label = "Tabs" }, function(ui)
      ui.switch(key, function(ui)
        local active = ui.field(g, "active")
        local tabs = ui.items(ui.field(g, "tabs"))
        ui.row({ gap = 2, width = "fill" }, function(ui)
          for _, t in ipairs(tabs) do
            ui.column({ pad = { top = 4 }, share = 1 / #tabs, most = 260 }, function(ui)
              tab(ui, t, active ~= nil and ui.field(t, "id") == active, ui.field(g, "marked"))
            end)
          end
        end)
        -- the book of a Markdown file: its text as a page, and back
        for _, t in ipairs(tabs) do
          local name = ui.field(t, "title"):lower():gsub(" %(page%)$", "")
          if ui.field(t, "id") == active and (name:match("%.md$") or name:match("%.markdown$")) then
            ui.column({ pad = { top = 8 } }, function(ui)
              ui.icon_button("book-open", "Show as page or as text", "view.as-page", t,
                             { width = 22, height = 22, flat = true, colour = "subtle", glyph = 14 })
            end)
          end
        end
      end)
    end)
  end)
end)
