-- The start page, built to the approved `welcome-draft.html` (docs/specs/drgnx/the-look/): a block 720 px wide (the
-- editor card is the card) with the name (the heading size), one line under it, and the columns: Recent (the project's
-- recent folders, each row a `Recent`, which has a presentation of its own and opens on a click) and Start (the actions
-- to get into a project, each a row: an icon, its name and its key). With no recent project the Start column is the page's
-- one column (the draft's first run). `s` is the `Start` model that the app keeps. It shows only while the window has no
-- project: the window's centre embeds it with `ui.embed("welcome", start)` then (`window.luau`). Opening a folder is
-- local, so the page works with no hub.
local ui = require "drgnx.ui"

-- A section line: 11.5 px, subtle, strong.
local function section(ui, title)
  ui.row({ pad = { x = 8, y = 4 } }, function(ui)
    ui.text(title, { style = "subtle", colour = "subtle" })
  end)
end

-- One action of the Start column: the draft's `.arow` (30 px, radius r-btn, an icon, the name, the key at the end).
local function action(ui, icon, name, command, key, first)
  ui.row({ press = command, width = "fill", center = true, gap = 8, pad = { x = 8, y = 6 }, round = "r-btn", label = name,
           autofocus = first }, function(ui)
    ui.icon(icon, { colour = "subtle" })
    ui.text(name)
    ui.spacer()
    ui.keycap(key)
  end)
end

-- One status line: an icon and its words in a tinted row (the draft's `.inplace`).
local function note(ui, icon, tint, colour, text)
  ui.row({ center = true, gap = 8, pad = { x = 9, y = 7 }, fill = tint, ring = "current", round = "r-btn" }, function(ui)
    ui.icon(icon, { colour = colour })
    ui.text(text, { style = "subtle", colour = "fg", width = "fill", wrap = true })
  end)
end

ui.doc("welcome", function(ui, s)
  ui.when(function() return s.shown end, function(ui)
    ui.column({ width = 720, pad = { x = 40, y = 36 }, gap = 14, label = "Welcome" }, function(ui)
      ui.text("drgnx", { style = "display" })
      ui.text("Open a project to start.", { colour = "muted" })
      ui.row({ gap = 28 }, function(ui)
        ui.when(function() return s.has_recent end, function(ui)
          ui.column({ gap = 2, width = 300 }, function(ui)
            section(ui, "Recent")
            ui.each(ui.field(s, "recent"), function(ui, r) ui.show(r) end)
          end)
        end)
        ui.column({ gap = 2, width = 300 }, function(ui)
          -- the draft's first run has no heading: the rows follow the line directly; with a Recent column, "Start" names it
          ui.when(function() return s.has_recent end, function(ui) section(ui, "Start") end)
          action(ui, "folder-open", "Open folder\u{2026}", "file.open-folder", "Ctrl O", true)
          action(ui, "search", "All commands", "palette.open", "Ctrl Shift P", false)
        end)
      end)
      -- the status lines at the foot: a hub that is away says why, with what needs it (the draft's `.inplace.warn`); a hub that
      -- answers says what indexing runs on, or why there is no GPU for it (the draft's `.inplace.info` and `.inplace.err`)
      ui.when(function() return s.away ~= "" end, function(ui)
        note(ui, "unplug", "warn-tint", "warn",
             function() return s.away .. " Search, agents and the index need it; files open without it." end)
      end)
      ui.when(function() return s.gpu ~= "" and s.gpu_tone == "ok" end, function(ui)
        note(ui, "circle-check", "info-tint", "info", function() return s.gpu end)
      end)
      ui.when(function() return s.gpu ~= "" and s.gpu_tone == "warn" end, function(ui)
        note(ui, "circle-alert", "warn-tint", "warn", function() return s.gpu end)
      end)
      ui.when(function() return s.gpu ~= "" and s.gpu_tone == "error" end, function(ui)
        note(ui, "circle-alert", "error-tint", "error", function() return s.gpu end)
      end)
    end)
  end)
end)
