-- The status bar: the approved look's `.status`. 24 px high, 8 px of room at
-- each end, 2 px between the segments (20 px high, 6 px of room, radius 4): each segment has 7 px of room, so that the
-- two parts of the cursors' words stand together. A segment with no text is not shown; when the bar is narrow, the ones
-- with the lowest `drop` go first, and no part but a long branch name is cut.
local ui = require "drgnx.ui"

local function seg(ui, opts, body)
  opts.height = 20
  opts.center = true
  opts.gap = 5
  opts.pad = opts.pad or { x = 7 }
  opts.round = "r-chip"
  ui.row(opts, body)
end

-- the file's own words: the order in which they go, and the room of the two that are read as one
local words = {
  { name = "cursors", drop = 11, pad = { left = 7 }, tag = "position" },
  { name = "outside", drop = 9, pad = { x = 0 }, tag = "position" },
  { name = "cursor", drop = 12, after = { left = 14, right = 7 }, tag = "position" },
  { name = "indent", drop = 3 },
  { name = "encoding", drop = 4 },
  { name = "eol", drop = 5 },
  { name = "language", drop = 6 },
}

local function tone(s)
  if s.hub_tone == "ok" then return "ok" end
  if s.hub_tone == "warn" then return "warn" end
  if s.hub_tone == "error" then return "error" end
  return "muted"
end

ui.present("StatusBar", function(ui, s)
  ui.row({ height = 24, center = true, gap = 0, pad = { x = 7 }, role = "status", label = "Status bar" }, function(ui)
    -- the button that shows or hides the left panel: it is the last to go in a narrow window
    ui.when(function() return not s.empty end, function(ui)
      ui.switch(function() return s.panel and "shown" or "hidden" end, function(ui, state)
        local label = state == "shown" and "Hide the left panel" or "Show the left panel"
        seg(ui, { role = "button", label = label, press = "panel.toggle", tag = "panel-button" }, function(ui)
          ui.icon("panel-left", { width = 14, height = 14, colour = "muted" })
        end)
      end)
    end)
    -- the branch, or the commit that is checked out with none: only a long name is cut, and it goes after the file's words
    ui.when(function() return s.branch ~= "" or s.commit ~= "" end, function(ui)
      ui.switch(function() return s.branch .. "\n" .. s.commit .. "\n" .. s.ahead .. "\n" .. s.behind .. "\n" .. s.changes end, function(ui)
        local ahead, behind = ui.field(s, "ahead"), ui.field(s, "behind")
        local changes = ui.field(s, "changes")
        local name, commit = ui.field(s, "branch"), ui.field(s, "commit")
        local label, moved = "Branch " .. name, {}
        if commit ~= "" then name, label = commit, "No branch, commit " .. commit end
        for _, way in ipairs({ { ahead, "↑", " ahead" }, { behind, "↓", " behind" } }) do
          if way[1] > 0 then
            moved[#moved + 1] = way[2] .. way[1]
            label = label .. ", " .. way[1] .. (way[1] == 1 and " commit" or " commits") .. way[3]
          end
        end
        if changes > 0 then
          -- never "99+": the number is whole, with a comma at each thousand
          local n, hit = tostring(changes), 0
          repeat n, hit = n:gsub("^(%d+)(%d%d%d)", "%1,%2") until hit == 0
          moved[#moved + 1] = "· " .. n
          label = label .. ", " .. n .. (changes == 1 and " changed file" or " changed files")
        end
        seg(ui, { drop = 13, role = "group", label = label, tag = "branch" }, function(ui)
          ui.icon("git-branch", { width = 14, height = 14, colour = "muted" })
          ui.text(name, { style = "small", cut = true, most = 200 })
          if #moved > 0 then ui.text(table.concat(moved, " "), { style = "small", colour = "subtle" }) end
        end)
      end)
    end)
    -- a window with no project shows only the hub
    ui.when(function() return not s.empty end, function(ui)
      seg(ui, { drop = 10 }, function(ui)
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
      ui.row({ center = true }, function(ui)
        seg(ui, {}, function(ui)
          ui.icon("folder-open", { width = 14, height = 14, colour = "muted" })
          ui.text(function() return "Opening " .. s.opening .. "\u{2026}" end, { style = "small" })
        end)
        seg(ui, { press = "open.cancel", label = "Stop opening the project" }, function(ui)
          ui.text("Cancel", { style = "small", colour = "fg" })
        end)
      end)
    end)
    ui.when(function() return s.languages ~= "" end, function(ui)
      seg(ui, { drop = 8, press = "extensions.choose", label = "Show the languages" }, function(ui)
        ui.icon("package", { width = 14, height = 14, colour = "muted" })
        ui.text(function() return s.languages end, { style = "small", colour = "muted" })
      end)
    end)
    ui.when(function() return s.ai ~= "" end, function(ui)
      seg(ui, { drop = 8, press = "settings.open", label = "Show the settings" }, function(ui)
        ui.icon("sparkle", { width = 14, height = 14, colour = "muted" })
        ui.text(function() return s.ai end, { style = "small", colour = "muted" })
      end)
    end)
    ui.when(function() return s.tests ~= "" end, function(ui)
      seg(ui, { drop = 7 }, function(ui)
        ui.icon("circle-check", { width = 14, height = 14, colour = "ok" })
        ui.text(function() return s.tests end, { style = "small", colour = "ok" })
      end)
    end)
    ui.when(function() return s.jobs > 0 end, function(ui)
      seg(ui, { drop = 7 }, function(ui)
        ui.icon("layers", { width = 14, height = 14, colour = "muted" })
        ui.text(function() return s.jobs .. " jobs" end, { style = "small" })
      end)
    end)
    -- the hub's cards that wait for an answer: the count stays when the bar is narrow, and a click opens them
    ui.when(function() return s.debug ~= "" end, function(ui)
      seg(ui, { drop = 14, role = "button", press = "debug.focus", tag = "debug" }, function(ui)
        ui.icon("bug", { width = 14, height = 14, colour = "warn" })
        ui.text(function() return s.debug end, { style = "small", colour = "warn", cut = true, most = 260 })
      end)
    end)
    ui.when(function() return s.cards > 0 end, function(ui)
      seg(ui, { drop = 16, role = "button", press = "cards.open", tag = "cards" }, function(ui)
        ui.icon("shield", { width = 14, height = 14, colour = "warn" })
        ui.text(function() return s.cards .. (s.cards == 1 and " card waits" or " cards wait") end,
                { style = "small", colour = "fg" })
      end)
    end)
    ui.spacer()
    -- a crash would lose what is typed: it stays when the bar is narrow
    ui.when(function() return s.not_kept ~= "" end, function(ui)
      seg(ui, { drop = 14, role = "status" }, function(ui)
        ui.icon("triangle-alert", { width = 14, height = 14, colour = "warn" })
        -- the text's own colour, which every ground keeps readable: the icon says that it is a warning
        ui.text(function() return s.not_kept end, { style = "small", colour = "fg" })
      end)
    end)
    -- the user stopped the keeping of texts: a click starts it again
    ui.when(function() return s.paused ~= "" end, function(ui)
      seg(ui, { drop = 14, role = "status", press = "history.pause" }, function(ui)
        ui.text(function() return s.paused end, { style = "small" })
      end)
    end)
    -- a paste that has no text yet, and what may wait for it: it is the last word to go
    ui.when(function() return s.pasting ~= "" end, function(ui)
      seg(ui, { drop = 15, role = "status" }, function(ui)
        ui.text(function() return s.pasting end, { style = "small" })
      end)
    end)
    -- the answer to a key that changed nothing, until the next one
    ui.when(function() return s.said ~= "" end, function(ui)
      seg(ui, { drop = 14, role = "status" }, function(ui)
        ui.text(function() return s.said end, { style = "small", colour = "fg" })
      end)
    end)
    -- what happened to the file on the disk. The words are a button when they are of files that do not show
    ui.when(function() return s.changed ~= "" end, function(ui)
      ui.switch(function() return s.changed_opens and "opens" or "" end, function(ui, key)
        local opts = { drop = 14, role = "status" }
        if key == "opens" then opts = { drop = 14, press = "file.open-changed" } end
        seg(ui, opts, function(ui)
          ui.text(function() return s.changed end, { style = "small" })
        end)
      end)
    end)
    -- why a save wrote nothing stays when the bar is narrow; the bare words go first, as the tab has the mark
    ui.when(function() return s.unsaved ~= "" end, function(ui)
      ui.switch(function() return s.unsaved == "Not saved" and "" or "why" end, function(ui, key)
        local opts = key == "why" and { drop = 16, role = "status" } or { drop = 0 }
        seg(ui, opts, function(ui)
          ui.text(function() return s.unsaved end, { style = "small" })
        end)
      end)
    end)
    ui.when(function() return s.hub ~= "" end, function(ui)
      seg(ui, { drop = 1 }, function(ui)
        ui.icon("shield", { width = 14, height = 14, colour = "muted" })
        ui.text(function() return s.hub end, { style = "small" })
      end)
    end)
    ui.when(function() return s.index ~= "" end, function(ui)
      seg(ui, { drop = 2, tag = "index" }, function(ui)
        ui.icon("clock", { width = 14, height = 14, colour = "muted" })
        ui.text(function() return s.index end, { style = "small" })
      end)
    end)
    -- one segment for each of the file's words. While the file is read they keep their room (`hold`), so that no other
    -- part of the bar moves. The room after the words of the cursors is before the word that follows, as the second part of
    -- them can go
    for _, word in ipairs(words) do
      ui.when(function() return s[word.name] ~= "" end, function(ui)
        ui.switch(function()
          if s.hold then return "hold" end
          return word.after and s.cursors ~= "" and "after" or "shown"
        end, function(ui, key)
          local pad = key == "after" and word.after or word.pad
          seg(ui, { drop = word.drop, pad = pad, unseen = key == "hold", tag = word.tag }, function(ui)
            ui.text(function() return s[word.name] end, { style = "small" })
          end)
        end)
      end)
    end
    -- the mirror of the button at the left: it shows or hides the agents panel. While the panel is hidden, it says how
    -- many agents wait for an answer
    ui.when(function() return not s.empty end, function(ui)
      ui.switch(function() return (s.right_panel and "shown" or "hidden") .. (s.needs_you > 0 and " waits" or "") end,
                function(ui, key)
        local shown = key:find("shown", 1, true) ~= nil
        local waits = not shown and key:find(" waits", 1, true) ~= nil
        local label = shown and "Hide the agents panel" or "Show the agents panel"
        seg(ui, { role = "button", label = label, press = "agent.toggle", tag = "agents-button" }, function(ui)
          if waits then
            ui.text(function() return tostring(s.needs_you) end, { style = "small", colour = "warn" })
          end
          ui.icon("panel-right", { width = 14, height = 14, colour = waits and "warn" or "muted" })
        end)
      end)
    end)
  end)
end)
