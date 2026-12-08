-- An agent's message (spec §5.3), as samples/models.rs's `Present for Message`.
local ui = require "drgnx.ui"

ui.present("Message", function(ui, m)
  ui.card({ level = "in-buffer" }, function(ui)
    ui.row(function(ui)
      ui.text(function() return m.author end)
      ui.text(function() return m.time end, { style = "muted" })
    end)
    ui.text(function() return m.body end)
  end)
end)

ui.doc("message", function(ui, m)
  ui.show(m)
end)
