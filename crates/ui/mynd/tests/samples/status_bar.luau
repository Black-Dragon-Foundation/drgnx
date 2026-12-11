-- The status bar (spec §5.3, the shipped chrome's form), as samples/docs.rs's `status_bar`.
local ui = require "drgnx.ui"

ui.present("Segment", function(ui, s)
  ui.text(function() return s.text end)
end)

ui.doc("status_bar", function(ui, branch, hub, cursor, language, notices)
  ui.row({ height = 24, gap = 12 }, function(ui)
    ui.show(branch, nil, { drop = 3 })
    ui.show(hub, nil, { drop = 1 })
    ui.spacer()
    ui.show(cursor, nil, { drop = 4 })
    ui.show(language, nil, { drop = 2 })
    ui.show(notices, nil, { drop = 5 })
  end)
end)
