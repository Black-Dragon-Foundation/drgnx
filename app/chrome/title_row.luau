-- The title row: the approved look's `.titlebar`. 38 px high, 8 px of room at each end, 10 px between the parts: the
-- project's name, a button that opens the list of projects; the search field in the middle (440 px); then the needs-you
-- and agents chips and the window's buttons. The window moves with what is free of it (`app/src/window_frame.rs`), so
-- `middle` keeps 60 px free in one piece and says what gives way in a narrow window; `drop` marks the part that may go.
-- The tags `title`, `title-name` and `title-field` say what a press there does.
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

-- The name has a ground only under the pointer and while its list is open (high contrast has a line then too).
local function name(ui, t)
  local project, window, open = ui.field(t, "project"), ui.field(t, "window"), ui.field(t, "listing")
  local words = project == "" and "Open a project" or project
  ui.row({ height = 26, center = true, gap = 6, pad = { x = 8 }, round = "r-btn", tag = "title-name", role = "button",
           label = project == "" and words or "Project " .. project, press = "project.list",
           fill = open and "control" or nil, ring = open and "current" or nil, colour = open and "border-strong" or nil },
         function(ui)
    ui.text(function() return t.project == "" and words or t.project end,
            { style = "strong", colour = "fg", cut = true, most = 160 })
    if window ~= "" then ui.text(window, { colour = "subtle" }) end
    ui.icon("chevron-down", { colour = "muted", width = 14 })
  end)
end

-- The field holds what its width has room for: from 260 px all its words, from 160 its key, from 88 a word, else its icon.
local function search(ui, t, ring)
  ui.row({ height = 26, center = true, fill = "panel", ring = ring, round = "r-btn", tag = "title-field",
           role = "button", label = "Search files and commands", press = "palette.quick-open" }, function(ui)
    ui.room({ 88, 160, 260 }, function(ui, room)
      ui.switch(function() return room.wide end, function(ui, reached)
        local wide = tonumber(reached)
        ui.row({ width = "fill", center = true, gap = 8, pad = { x = wide > 0 and 10 or 6 } }, function(ui)
          ui.icon("search", { colour = "subtle", width = 14 })
          if wide == 0 then return end
          ui.text(wide > 2 and "Search files and commands" or "Search", { colour = "subtle", cut = true })
          if wide > 1 then
            ui.spacer()
            ui.when(function() return t.quick_open_key ~= "" end, function(ui)
              ui.keycap(function() return t.quick_open_key end)
            end)
          end
        end)
      end)
    end, { width = "fill" })
  end)
end

ui.present("TitleRow", function(ui, t)
  ui.row({ height = 38, middle = true, gap = 10, pad = { x = 8 }, role = "toolbar", label = "Title row",
           tag = "title" }, function(ui)
    ui.switch(function() return t.project .. "\n" .. t.window .. (t.listing and "\nopen" or "") end, function(ui)
      name(ui, t)
    end)
    ui.switch(function() return t.searching and "focus" or "border" end, function(ui, ring) search(ui, t, ring) end)
    ui.when(function() return t.needs_you > 0 end, function(ui)
      chip(ui, { fill = "attention-tint", colour = "attention", round = "r-card", role = "status" }, function(ui)
        ui.text(function() return "● " .. t.needs_you .. (t.needs_you == 1 and " needs you" or " need you") end,
                { style = "small", colour = "attention-fg" })
      end)
    end)
    ui.when(function() return t.agents > 0 end, function(ui)
      chip(ui, { fill = "accent-tint", colour = "accent-fg", round = "r-card", drop = 1 }, function(ui)
        ui.icon("bot", { colour = "accent-fg" })
        ui.text(function() return t.agents .. (t.agents == 1 and " agent" or " agents") end,
                { style = "small", colour = "accent-fg" })
      end)
    end)
    ui.row({ gap = 4, role = "group", label = "Window", tag = "title-buttons" }, function(ui)
      ui.icon_button("minus", "Minimise", "window.minimise", t, { width = 26, height = 26, flat = true, colour = "muted" })
      ui.icon_button("square", "Maximise", "window.maximise", t,
                     { width = 26, height = 26, flat = true, colour = "muted", glyph = 12 })
      ui.icon_button("x", "Close", "window.close", t, { width = 26, height = 26, flat = true, colour = "muted" })
    end)
  end)
end)
