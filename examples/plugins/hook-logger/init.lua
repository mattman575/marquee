-- Logs every event to ~/.local/state/marquee/plugins.log (info level).
-- Set `verbose = true` under [plugins.hook-logger.settings] to log whole events;
-- by default item_added only logs how many items arrived.

local verbose = marquee.settings.verbose == true

for _, event in ipairs { "scan_complete", "item_added", "playback_start",
                         "playback_progress", "playback_stop", "watched" } do
  marquee.on(event, function(e)
    if event == "item_added" and not verbose then
      marquee.log.info(("item_added: %d item(s)"):format(#e.items))
    else
      marquee.log.info(event .. " " .. marquee.json.encode(e))
    end
  end)
end
