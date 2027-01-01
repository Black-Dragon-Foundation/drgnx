-- The title row: the approved look's `.titlebar`. 38 px high, 8 px of room at each end, 10 px between the parts: the
-- project's name, a button that opens the list of projects; the search icon, which opens the card of files and commands;
-- then, at the end, the needs-you and agents chips and the window's buttons. The window moves with what is free of it
-- (`app/src/window_frame.rs`), so `free_room` keeps 60 px free in one piece and says what gives way in a narrow window;
-- `drop` marks the part that may go. The tags `title`, `title-name` and `title-search` say what a press there does.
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

-- The icon has a ground only under the pointer and while its card is open, as the name has.
local function search(ui, open)
  ui.row({ width = 26, height = 26, center = true, pad = { x = 6 }, round = "r-btn", tag = "title-search",
           role = "button", label = "Search files and commands", press = "palette.quick-open",
           fill = open and "control" or nil, ring = open and "current" or nil, colour = open and "border-strong" or nil },
         function(ui)
    ui.icon("search", { colour = "muted", width = 14 })
  end)
end

ui.present("TitleRow", function(ui, t)
  ui.row({ height = 38, free_room = true, gap = 10, pad = { x = 8 }, role = "toolbar", label = "Title row",
           tag = "title" }, function(ui)
    ui.switch(function() return t.project .. "\n" .. t.window .. (t.listing and "\nopen" or "") end, function(ui)
      name(ui, t)
    end)
    ui.switch(function() return t.searching and "open" or "" end, function(ui, open) search(ui, open ~= "") end)
    ui.when(function() return t.needs_you > 0 end, function(ui)
      chip(ui, { fill = "attention-tint", colour = "attention", round = "r-card", role = "status" }, function(ui)
        ui.text(function() return "● " .. t.needs_you .. (t.needs_you == 1 and " needs you" or " need you") end,
                { style = "small", colour = "attention-fg" })
      end)
    end)
    ui.when(function() return t.paused end, function(ui)
      chip(ui, { fill = "warn-tint", colour = "warn", round = "r-card", role = "button", press = "debug.focus",
                 label = "The program is paused: show Run and Debug", drop = 1 }, function(ui)
        ui.icon("bug", { colour = "warn" })
        ui.text("Paused", { style = "small", colour = "warn" })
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
