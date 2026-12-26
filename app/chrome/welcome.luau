-- The start page, built to the approved `welcome-draft.html` (docs/specs/drgnx/the-look/): a block 720 px wide (the
-- editor card is the card) with the name (the heading size), one line under it, and the columns: Recent (the project's
-- recent folders, each row a `Recent`, which has a presentation of its own and opens on a click) and Start (the actions
-- to get into a project, each a row: an icon, its name and its key). With no recent project the Start column is the page's
-- one column (the draft's first run). `s` is the `Start` model that the app keeps. It shows only while the window has no
-- project: the window's centre embeds it with `ui.embed("welcome", start)` then (`window.luau`). Opening a folder is
-- local, so the page works with no hub.
local ui = require "drgnx.ui"

-- One action of the Start column: the kit's list row with an icon, the name and the key at the end.
local function action(ui, icon, name, command, key, first)
  ui.list_row({ press = command, width = "fill", label = name, autofocus = first }, function(ui)
    ui.icon(icon, { colour = "subtle", width = 14 })
    ui.text(name, { style = "label" })
    ui.spacer()
    ui.when(function() return key() ~= "" end, function(ui) ui.keycap(key) end)
  end)
end

-- FIRST: the first action takes the focus (with recent projects, the first of those has it instead). KEY is a function:
-- the action's key from the keymap.
local function starts(ui, s, first)
  action(ui, "folder-open", "Open folder\u{2026}", "file.open-folder", function() return s.open_key end, first)
  action(ui, "search", "All commands", "palette.open", function() return s.palette_key end, false)
end
ui.doc("welcome", function(ui, s)
  ui.when(function() return s.shown end, function(ui)
    ui.column({ width = 720, height = "fill", pad = { x = 40, y = 36 }, gap = 14, label = "Welcome" }, function(ui)
      -- the line stands 8 px nearer the name than the page's gap (the draft's `margin-top: -8px`)
      ui.column({ gap = 6 }, function(ui)
        ui.text("drgnx", { style = "display" })
        ui.text("Open a project to start.", { colour = "muted" })
      end)
      ui.row({ gap = 28 }, function(ui)
        ui.when(function() return s.has_recent end, function(ui)
          ui.column({ gap = 2, width = "fill" }, function(ui)
            ui.section("Recent")
            ui.each(ui.field(s, "recent"), function(ui, r) ui.show(r) end)
          end)
          ui.column({ gap = 2, width = "fill" }, function(ui)
            ui.section("Start")
            starts(ui, s, false)
          end)
        end)
        -- the draft's first run has no heading and no Recent column: the rows follow the line directly
        ui.when(function() return not s.has_recent end, function(ui)
          ui.column({ gap = 2, width = 360 }, function(ui) starts(ui, s, true) end)
        end)
      end)
      -- the status lines at the foot: a hub that is away says why, with what needs it (the draft's `.inplace.warn`); a hub that
      -- answers says what indexing runs on, or why there is no GPU for it (the draft's `.inplace.info` and `.inplace.err`)
      ui.spacer()
      ui.when(function() return s.away ~= "" end, function(ui)
        ui.notice("unplug", "warn",
                  function() return s.away .. " Search, agents and the index need it; files open without it." end)
      end)
      ui.when(function() return s.gpu ~= "" and s.gpu_tone == "ok" end, function(ui)
        ui.notice("circle-check", "info", function() return s.gpu end)
      end)
      ui.when(function() return s.gpu ~= "" and s.gpu_tone == "warn" end, function(ui)
        ui.notice("cpu", "warn", function() return s.gpu end)
      end)
      ui.when(function() return s.gpu ~= "" and s.gpu_tone == "error" end, function(ui)
        ui.notice("cpu", "error", function() return s.gpu end)
      end)
    end)
  end)
end)
