-- Installed by `the-editor rex-setup`, which overwrites this file.
-- The editor's panes run this action to show their pickers in Rex.
rex.action{
  name        = "the_editor_pick",
  title       = "the-editor: pick",
  description = "Shows a picker for the-editor. The editor runs this itself.",
  args        = { title = "string", items = "array" },
  run         = function(ctx, args)
    local id, why, detail = rex.ui.pick{ title = args.title, items = args.items, timeout = 3600 }
    return { id = id, why = why, detail = detail }
  end,
}
