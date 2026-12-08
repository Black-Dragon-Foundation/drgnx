-- The diff view (spec §5.3), as samples/docs.rs's `diff`: two linked views, their marks, a minimap over the new side.
local ui = require "drgnx.ui"

ui.doc("diff", function(ui, old, new, hunks, removed, added, comments)
  ui.stack(function(ui)
    ui.split(hunks, function(ui)
      ui.view(old, { read_only = true, decorate = { { removed, "removed" } } })
      ui.view(new, { decorate = { { added, "added" }, { comments, "presented" } } })
    end)
    ui.minimap(new, { at = "right" })
  end)
end)
