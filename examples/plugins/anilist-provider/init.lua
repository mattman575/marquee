-- Metadata for anime shows from AniList (https://anilist.co), asked before TMDB.
--
-- Only shows whose folder path contains /Anime/ are looked up here (change it with
-- `folder = "/Something/"` under [plugins.anilist-provider.settings]); everything
-- else goes to TMDB as usual. AniList has one entry per season, so this works best
-- for shows with a single season folder.

local API = "https://graphql.anilist.co"
local folder = marquee.settings.folder or "/Anime/"

local function graphql(query, variables)
  local body = marquee.json.encode { query = query, variables = variables }
  local r, err = marquee.http.post(API, body, {
    headers = { ["Content-Type"] = "application/json", Accept = "application/json" },
    timeout = 15,
  })
  if not r then error("AniList: " .. err) end
  if r.status == 429 then error("AniList: rate limited, try again in a minute") end
  local data = marquee.json.decode(r.body)
  if r.status ~= 200 or data.errors then
    local msg = data.errors and data.errors[1] and data.errors[1].message or ("HTTP " .. r.status)
    error("AniList: " .. msg)
  end
  return data.data
end

local SEARCH = [[
query ($search: String) {
  Page(perPage: 8) {
    media(search: $search, type: ANIME, sort: SEARCH_MATCH) {
      id format startDate { year } title { romaji english }
    }
  }
}]]

local DETAILS = [[
query ($id: Int) {
  Media(id: $id, type: ANIME) {
    id title { romaji english native } description(asHtml: false)
    startDate { year month day } status episodes duration genres averageScore
    tags { name rank isMediaSpoiler } coverImage { extraLarge } bannerImage
    streamingEpisodes { title }
  }
}]]

-- Compare titles loosely: lowercase letters and digits only.
local function norm(s) return (s or ""):lower():gsub("[^%w]", "") end

local function score(q, m)
  local want = norm(q.title)
  local s = 0.6
  if want == norm(m.title.english) or want == norm(m.title.romaji) then s = 0.9 end
  if q.year and m.startDate and m.startDate.year then
    s = s + (m.startDate.year == q.year and 0.1 or -0.2)
  end
  if m.format == "TV" or m.format == "TV_SHORT" then s = s + 0.05 end
  return math.max(0, math.min(1, s))
end

local STATUS = { FINISHED = "Ended", RELEASING = "Returning Series", NOT_YET_RELEASED = "Planned",
                 CANCELLED = "Canceled", HIATUS = "Returning Series" }

local function date(d)
  if not (d and d.year and d.month and d.day) then return nil end
  return ("%04d-%02d-%02d"):format(d.year, d.month, d.day)
end

marquee.provider {
  name = "anilist",
  kinds = { "show" },
  priority = 50,
  applies = function(q) return (q.path or ""):find(folder, 1, true) ~= nil end,

  search = function(q)
    local data = graphql(SEARCH, { search = q.title })
    local out = {}
    for _, m in ipairs(data.Page.media) do
      out[#out + 1] = { id = m.id, title = m.title.english or m.title.romaji,
                        year = m.startDate and m.startDate.year, score = score(q, m) }
    end
    table.sort(out, function(a, b) return a.score > b.score end)
    return out
  end,

  details = function(id)
    local m = graphql(DETAILS, { id = tonumber(id) }).Media
    local tags = {}
    for _, t in ipairs(m.tags or {}) do
      if not t.isMediaSpoiler and (t.rank or 0) >= 60 then tags[#tags + 1] = t.name end
    end
    -- AniList's streaming episode titles look like "Episode 3 - Title".
    local episodes = {}
    for _, e in ipairs(m.streamingEpisodes or {}) do
      local n, title = (e.title or ""):match("^Episode (%d+)%s*%-%s*(.+)$")
      if n then episodes[#episodes + 1] = { number = tonumber(n), title = title } end
    end
    local overview = m.description and m.description:gsub("<br>", "\n"):gsub("<[^>]+>", "")
    return {
      title = m.title.english or m.title.romaji,
      original_title = m.title.native,
      year = m.startDate and m.startDate.year,
      release_date = date(m.startDate),
      overview = overview,
      genres = m.genres,
      tags = tags,
      rating = m.averageScore and m.averageScore / 10,
      runtime = m.duration,
      status = STATUS[m.status],
      poster_url = m.coverImage and m.coverImage.extraLarge,
      fanart_url = m.bannerImage,
      seasons = #episodes > 0 and { { number = 1, episodes = episodes } } or nil,
    }
  end,
}
