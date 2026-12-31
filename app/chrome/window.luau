-- The window: the approved look's `.win`. Islands on the gap: the title row,
-- a row of cards (the left dock, the centre's groups, the right dock; 6 px between them and from the window's edge) and
-- the status bar. The cards come from the window's view (`WindowView`): a region that is hidden or folded has no card,
-- and a closed group has none either, at the next frame. A width is a `ui.switch` key, so a resize of a dock builds its
-- card again; the centre's tree is built again when the view writes a new one (`tree_gen`).
local ui = require "drgnx.ui"

local GAP = 6

-- The centre's part S inside a split along AXIS (nil: the centre itself): a group is a card that takes its share of the
-- split, a split is a row or a column of its parts.
-- WELCOME: the window shows the start page, whose card has the panel's fill.
local function centre(ui, s, axis, v, welcome)
  local weight = ui.field(s, "weight") / 1000
  local size = { width = "fill", height = "fill" }
  if axis == "row" then size.width = { fill = weight } end
  if axis == "column" then size.height = { fill = weight } end
  local group = ui.field(s, "group")
  if group ~= nil then
    local fill = welcome and ui.field(s, "focused") and "panel" or "editor"
    local opts = { level = "raised", fill = fill, width = size.width, height = size.height }
    ui.card(opts, function(ui)
      ui.show(group)
      -- resize mode, or full size (`app/src/tiles.rs`)
      ui.when(function() return s.mark ~= "" end, function(ui)
        ui.row({ width = "fill", pad = { x = 8, y = 2 }, role = "status" }, function(ui)
          ui.text(function() return s.mark end, { style = "subtle", colour = "accent" })
        end)
      end)
      -- what happened to the file of a text that is not saved
      local strip = ui.field(s, "strip")
      if strip ~= nil then ui.show(strip) end
      local crumbs = ui.field(s, "crumbs")
      if crumbs ~= nil then ui.show(crumbs) end
      -- the place of the tab that shows: the document `source:<tab>` (`app/src/pane.rs`)
      local function place()
        for i = 1, #group.tabs do
          local t = group.tabs[i]
          if t.id == group.active then return "source:" .. t.id end
        end
        return ""
      end
      ui.switch(place, function(ui, name)
        if name ~= "" then ui.embed(name) end
      end)
      -- a window with no project and no document: its editor area is the start page
      if ui.field(s, "focused") then
        ui.when(function() return v.welcome end, function(ui) ui.embed("welcome", ui.field(v, "start"), v) end)
      end
    end)
    return
  end
  local kind = ui.field(s, "axis")
  local kids = ui.items(ui.field(s, "kids"))
  local box = kind == "row" and ui.row or ui.column
  box({ width = size.width, height = size.height, gap = GAP }, function(ui)
    for _, k in ipairs(kids) do centre(ui, k, kind, v, welcome) end
  end)
end

-- A dock's card: its header, then the view it shows (BODY: the name of a document, "" for none, read when the key changes;
-- the document host is `ui.embed`). SIDE says which region the card is, for the drag of its divider.
local function dock(ui, side, header, width, focused, body)
  local opts = { level = "raised", width = width, height = "fill", tag = side }
  if focused then opts.ring = "accent" end
  ui.card(opts, function(ui)
    ui.switch(body, function(ui, key)
      -- BODY's key is the view's name, a bar, and the count of times its objects were made again. A view has a head
      -- of its own, so the dock shows no second one; with no name (the view is not made yet) it shows its header.
      -- A view that fails shows why.
      local name = string.match(key, "^[^|]*")
      if name ~= "" then ui.embed(name) else ui.show(header) end
    end)
  end)
end

-- The rail of places (shown when the app declares two or more).
local function rail(ui)
  ui.column({ width = 44, height = "fill", gap = 4, pad = { x = 4, y = 8 }, role = "toolbar", label = "Places" },
    function(ui) end)
end

ui.doc("window", function(ui, v)
  ui.column({ fill = "gap", width = "fill", height = "fill", label = "Window" }, function(ui)
    ui.show(ui.field(v, "title"))
    ui.row({ width = "fill", height = "fill", gap = GAP, pad = { x = GAP } }, function(ui)
      ui.when(function() return v.rail end, function(ui) rail(ui) end)
      -- with no project (the start page) a dock with no view of its own is not shown: never a blank card
      ui.switch(function() return v.left and not (v.welcome and v.left_view == "") and v.left_width or 0 end, function(ui, w)
        if tonumber(w) > 0 then
          dock(ui, "left", ui.field(v, "left_header"), tonumber(w), ui.field(v, "left_focus"), function() return v.left_view .. "|" .. v.left_gen end)
        end
      end)
      ui.switch(function() return v.tree_gen .. (v.welcome and "+start" or "") end, function(ui, key)
        local root = ui.field(v, "center")
        ui.row({ width = { fill = 1 }, height = "fill", gap = GAP }, function(ui)
          centre(ui, root, nil, v, key:find("+start", 1, true) ~= nil)
        end)
      end)
      ui.switch(function() return v.right and not v.welcome and (v.right_folded and 44 or v.right_width) or 0 end, function(ui, w)
        -- the folded dock has a view of its own: a strip with one button
        if tonumber(w) > 0 then
          dock(ui, "right", ui.field(v, "right_header"), tonumber(w), ui.field(v, "right_focus"), function() return v.right_view .. "|" end)
        end
      end)
    end)
    ui.show(ui.field(v, "status"))
  end)
end)
