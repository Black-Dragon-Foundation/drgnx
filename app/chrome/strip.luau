-- The strip over a text: the approved look's `.hstrip`. It says what happened to the file of a text that is not saved, and
-- has a button for each thing that the user can choose. `s` is the `Strip` model: `ask` says what is asked (empty: there is
-- no strip), and the words are the app's. The kit's strip gives way in a fixed order when the pane is narrow: the buttons
-- go under the words, then the second sentence goes, then the names are cut; no button is ever cut.
local ui = require "drgnx.ui"

-- the buttons of each question: the first one has the key cap, but where it does not only look
local answers = {
  branch = { cap = true,
    { "file.compare", "Compare" }, { "file.keep-mine", "Keep my text" }, { "file.keep-disk", "Show the file" } },
  absent = {
    { "file.keep-mine", "Keep my text" }, { "file.close-changed", "Close the tab" } },
  disk = { cap = true,
    { "file.compare", "See both" }, { "file.keep-mine", "Keep mine" }, { "file.keep-disk", "Keep the file's" } },
  -- the two texts cannot be joined: then the choice is between the two whole texts, and the words say so
  whole = { cap = true,
    { "file.compare", "See both" }, { "file.keep-mine", "Keep all of mine" }, { "file.keep-disk", "Keep the file's" } },
  gone = { cap = true,
    { "file.keep-mine", "Put the file back" }, { "file.close-changed", "Close the tab" } },
  text = { cap = true,
    { "file.compare", "See your text" }, { "file.keep-mine", "Keep mine" }, { "file.keep-disk", "Keep the file's" } },
  read = { cap = true,
    { "file.compare", "See your text" }, { "file.look-again", "Try again" } },
  save = { cap = true,
    { "file.save", "Try again" } },
  -- no copy of the text would be kept: the choice is asked once more, and the key with the cap goes back. The keys are
  -- on that button also when the arm of the question before had them (`focus`).
  lose = { cap = true, focus = true,
    { "file.go-back", "Go back" }, { "file.keep-disk", "Lose my text" } },
  ["lose-tab"] = { cap = true, focus = true,
    { "file.go-back", "Go back" }, { "file.close-changed", "Lose my text" } },
}

-- the question about the language pack of the file's language (`app::packs`). Its words are all here; `s.name` is the
-- language and `s.rest` why an install failed. No button has the key cap: Enter is the text's until the strip has the
-- keys, and no save moves them here. The close sign at the end is "Not now".
local refuse = { "pack.refuse", "Not for this project" }
local packs = {
  pack = { icon = "package", colour = "muted", close = true,
    says = function(name) return "Install " .. name .. " support?" end,
    more = "It adds colours. drgnx downloads it from github.com.",
    { "pack.install", "Install" }, refuse },
  ["pack-working"] = { icon = "package", colour = "muted",
    says = function(name) return "Installing " .. name .. " support..." end },
  ["pack-failed"] = { icon = "triangle-alert", colour = "warn", close = true,
    says = function(name) return name .. " support was not installed." end,
    { "pack.install", "Try again" }, refuse },
}

-- the languages that the project lacks (`app::extensions`): `s.name` is how many.
local function languages(ui, s)
  ui.strip({ label = "Language support" }, function(ui)
    ui.icon("package", { width = 14, height = 14, colour = "muted" })
    ui.text(function()
      if s.name == "1" then return "1 language in this project has no colours yet." end
      return s.name .. " languages in this project have no colours yet."
    end, { style = "medium", colour = "fg" })
    ui.text("The files open as plain text.", { style = "label", colour = "muted", drop = 1 })
    ui.button("extensions.choose", s, { small = true, words = "Choose\u{2026}" })
    ui.button("extensions.not-now", s, { small = true, quiet = true, words = "Not now" })
  end)
end

local function question(ui, s, ask, pack)
  ui.strip({ label = "Language support" }, function(ui)
    ui.icon(pack.icon, { width = 14, height = 14, colour = pack.colour })
    ui.text(function() return pack.says(s.name) end, { style = "medium", colour = "fg" })
    -- what an install does is never cut: in a narrow pane it takes a row of its own
    if pack.more then
      ui.text(pack.more, { style = "label", colour = "muted", wrap = true })
    elseif ask == "pack-failed" then
      ui.text(function() return s.rest end, { style = "label", colour = "muted", wrap = true })
    end
    for i, b in ipairs(pack) do
      ui.button(b[1], s, { small = true, quiet = i > 1, words = b[2] })
    end
    if pack.close then
      ui.icon_button("x", "Not now", "pack.later", s,
                     { width = 18, height = 18, flat = true, colour = "subtle", glyph = 14 })
    end
  end)
end

ui.present("Strip", function(ui, s)
  ui.switch(function() return s.ask end, function(ui, ask)
    if ask == "languages" then return languages(ui, s) end
    if packs[ask] then return question(ui, s, ask, packs[ask]) end
    local buttons = answers[ask]
    if not buttons then return end
    ui.strip({ label = "What happened to the file" }, function(ui)
      ui.icon("triangle-alert", { width = 14, height = 14, colour = "warn" })
      ui.row({ gap = 4, center = true }, function(ui)
        ui.text(function() return s.name end, { style = "medium", colour = "fg", share = 0.45 })
        ui.text(function() return s.says end, { style = "medium", colour = "fg" })
        ui.when(function() return s.branch ~= "" end, function(ui)
          ui.text(function() return s.branch end, { style = "medium", colour = "fg", cut = true })
        end)
        -- why a save failed is what the strip is there for: it is cut, and does not go
        local rest = { style = "label", colour = "muted" }
        if ask == "save" then rest.cut = true else rest.drop = 1 end
        ui.when(function() return s.rest ~= "" end, function(ui)
          ui.text(function() return s.rest end, rest)
        end)
      end)
      -- the warning before a choice that takes a whole text: a row of its own in a narrow pane, and never cut
      if ask == "whole" or ask == "text" or ask == "lose" or ask == "lose-tab" then
        ui.text(function() return s.warns end, { style = "label", colour = "muted", wrap = true })
      end
      for i, b in ipairs(buttons) do
        ui.button(b[1], s, { small = true, quiet = i > 1, words = b[2], cap = i == 1 and buttons.cap and "↵" or nil,
          autofocus = i == 1 and buttons.focus or nil })
      end
    end)
  end)
end)
