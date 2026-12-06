-- Views: extra tabs next to Movies / Shows / Playlists. `items` returns movies and
-- shows (rows from marquee.library, { kind = "show", id = N }, or plain movie ids)
-- in the order to show them. It runs when the tab is opened and after the library
-- changes. `icon` is one character before the name; the app's font has few
-- symbols (» • ◊ ∞ …), and an icon it can't draw is left out.

marquee.view {
  name = "Up next",
  icon = "»",
  items = function()
    local out = {}
    -- Shows you've started, then unwatched favorite movies.
    for _, s in ipairs(marquee.library.shows()) do
      local eps = marquee.library.episodes(s.id)
      local seen = 0
      for _, e in ipairs(eps) do if e.watched then seen = seen + 1 end end
      if seen > 0 and s.unwatched > 0 then out[#out + 1] = s end
    end
    for _, m in ipairs(marquee.library.movies { favorite = true, watched = false }) do
      out[#out + 1] = m
    end
    return out
  end,
}

marquee.view {
  name = "Recently added",
  icon = "•",
  items = function()
    local movies = marquee.library.movies()
    table.sort(movies, function(a, b) return a.added_at > b.added_at end)
    local out = {}
    for i = 1, math.min(40, #movies) do out[i] = movies[i] end
    return out
  end,
}

-- Filters: extra choices under "More filters" on the Movies (kind = "movie", the
-- default) or Shows tab. `test` gets each item (the same fields as
-- marquee.library.movies / shows) and returns true to keep it.

marquee.filter {
  name = "Under 100 minutes",
  test = function(m) return m.runtime ~= nil and m.runtime < 100 end,
}

marquee.filter {
  name = "Not in English",
  test = function(m) return m.language ~= nil and m.language ~= "English" end,
}

marquee.filter {
  name = "From the last century",
  test = function(m) return m.year ~= nil and m.year < 2000 end,
}

marquee.filter {
  name = "Still running",
  kind = "show",
  test = function(s) return s.status == "Returning Series" end,
}

-- Themes: pick one in Settings > Plugins. Unset fields keep marquee's own look.

marquee.theme {
  name = "Amber",
  accent = "#e5a00d",
  background = "#15130f",
  panel = "#1f1b15",
  rounding = 8,
}

marquee.theme {
  name = "Paper",
  dark = false,
  accent = "#2f6fdb",
  background = "#f4f1ea",
  panel = "#fbf9f4",
  text = "#26231e",
  rounding = 4,
}
