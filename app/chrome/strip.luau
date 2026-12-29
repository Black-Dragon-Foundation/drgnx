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

ui.present("Strip", function(ui, s)
  ui.switch(function() return s.ask end, function(ui, ask)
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
