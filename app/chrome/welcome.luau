-- The start page, built to the approved welcome draft: a block 720 px wide (the
-- editor card is the card) with the name (the heading size), one line under it, and the columns: Recent (the project's
-- recent folders, each row a `Recent`, which has a presentation of its own and opens on a click) and Start (the actions
-- to get into a project, each a row: an icon, its name and its key). With no recent project the Start column is the page's
-- one column (the draft's first run). `s` is the `Start` model that the app keeps. It shows only while the window has no
-- project: the window's centre embeds it with `ui.embed("welcome", start)` then (`window.luau`). Opening a folder is
-- local, so the page works with no hub. `v` is the window's `WindowView`, which says what the window opens now; a page
-- that is opened with no window has none.
local ui = require "drgnx.ui"

-- The word that ends the wait for an open (`app/src/open.rs`).
local function cancel(ui)
  ui.text("Cancel", { style = "small", colour = "fg", press = "open.cancel" })
end

-- A recent project that this window opens now: its row says so, with "Cancel" where the key was. Enter on it cancels,
-- as the row offers. The arms that take each other's place say `autofocus`, so the focus stays on the row that asked.
local function waiting_row(ui, r)
  ui.list_row({ press = "open.cancel", width = "fill", label = ui.field(r, "name"), autofocus = true }, function(ui)
    ui.icon("folder", { colour = "subtle", width = 14 })
    ui.text(function() return r.name end, { style = "name" })
    ui.text("Opening\u{2026}", { style = "small", width = "fill" })
    cancel(ui)
  end)
end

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
local function starts(ui, s, v, first)
  -- a folder that is no recent row is opened now: "Open folder…" says which, with "Cancel" where the key was
  -- a folder name has no "/", so "/back" is none
  local function said()
    if not v then return "" end
    if v.opening == "" and v.back_folder then return "/back" end
    return v.opening
  end
  ui.switch(said, function(ui, opening)
    if opening == "" or opening == "/back" then
      action(ui, "folder-open", "Open folder\u{2026}", "file.open-folder", function() return s.open_key end,
             first or opening == "/back")
    else
      ui.list_row({ press = "open.cancel", width = "fill", label = "Open folder\u{2026}", autofocus = true }, function(ui)
        ui.icon("folder-open", { colour = "subtle", width = 14 })
        ui.text("Open folder\u{2026}", { style = "label" })
        ui.text("Opening " .. opening .. "\u{2026}", { style = "small", width = "fill" })
        cancel(ui)
      end)
    end
  end)
  action(ui, "search", "All commands", "palette.open", function() return s.palette_key end, false)
end
ui.doc("welcome", function(ui, s, v)
  ui.when(function() return s.shown end, function(ui)
    ui.column({ width = 720, height = "fill", pad = { x = 40, y = 36 }, gap = 14, label = "Welcome" }, function(ui)
      -- the line stands 8 px nearer the name than the page's gap (the draft's `margin-top: -8px`)
      ui.column({ gap = 6 }, function(ui)
        ui.text("drgnx", { style = "display" })
        ui.text("Open a project to start.", { colour = "muted" })
      end)
      ui.when(function() return s.damaged end, function(ui)
        ui.row({ gap = 10, center = true }, function(ui)
          ui.icon("triangle-alert", { colour = "warn" })
          ui.text("drgnx could not read which files were open. Your files and your unsaved text are safe.",
                  { colour = "fg", wrap = true, width = "fill" })
        end)
      end)
      ui.row({ gap = 28 }, function(ui)
        ui.when(function() return s.has_recent end, function(ui)
          -- the rows follow their title with no gap; 2 px part the rows
          ui.column({ width = "fill" }, function(ui)
            ui.section("Recent")
            ui.column({ gap = 2, width = "fill" }, function(ui)
              -- each row has a switch of its own, so that the other rows stay built (and keep the focus)
              ui.each(ui.field(s, "recent"), function(ui, r)
                local function state()
                  if v and v.opening_row == r.index + 1 then return "waiting" end
                  return (v and v.back_row == r.index + 1) and "back" or "row"
                end
                ui.switch(state, function(ui, state)
                  if state == "waiting" then
                    waiting_row(ui, r)
                  elseif state == "back" then
                    ui.column({ width = "fill", autofocus = true }, function(ui) ui.show(r) end)
                  else
                    ui.show(r)
                  end
                end)
              end)
            end)
          end)
          ui.column({ width = "fill" }, function(ui)
            ui.section("Start")
            ui.column({ gap = 2, width = "fill" }, function(ui) starts(ui, s, v, false) end)
          end)
        end)
        -- the draft's first run has no heading and no Recent column: the rows follow the line directly
        ui.when(function() return not s.has_recent end, function(ui)
          ui.column({ gap = 2, width = 360 }, function(ui) starts(ui, s, v, true) end)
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
