-- The palette (spec §5.3), as samples/docs.rs's `palette`.
local ui = require "drgnx.ui"

ui.present("Command", function(ui, c)
  ui.text(function() return c.label end)
end, { default = "command.run" })

ui.doc("palette", function(ui, cmds)
  local s = ui.state { q = "" }
  local hits = ui.match(cmds, "label", function() return s.q end)
  ui.card({ level = "overlay", width = 600 }, function(ui)
    ui.input(s, "q", { hint = "Type a command", focused = true })
    ui.list(hits, function(ui, c) ui.show(c) end, { max_rows = 12 })
  end)
end)
