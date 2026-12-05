# File and folder naming

What marquee's parser (`crates/core/src/parse/`) understands. Every example here is
(or mirrors) a case in `crates/core/src/parse/tests.rs`; if a name you have is
misread, please open an issue with the path — see [CONTRIBUTING.md](../CONTRIBUTING.md).

Paths below are **relative to a library folder**. Each library folder has a kind
(`movies`, `tv` or `mixed`) that decides how its files are read.

## What gets scanned

- Video extensions: `mkv mp4 avi m4v mov webm ts wmv`.
- Skipped folders (any depth, case-insensitive): `sample(s)`, `extras`,
  `featurettes`, `trailers`, `behind the scenes`, `deleted scenes`, `interviews`,
  `nc`, `ncop`, `nced`, `creditless`, `other`, and hidden folders (`.name`).
- Skipped files: names ending in `-sample` / named `sample`.
- Symlinks are not followed unless `follow_symlinks = true`.
- Sidecars, when present, beat the file name:
  - `<video name>.nfo`, `movie.nfo`, `tvshow.nfo` (Kodi format: title, year,
    TMDB/IMDb ids, plot);
  - `<video name>-poster.jpg` / `<video name>-fanart.jpg`, and — when the item has a
    folder of its own — `poster`/`folder`/`cover` and `fanart`/`backdrop`/`background`
    (`.jpg`, `.jpeg`, `.png`, `.webp`), used instead of TMDB art.

## Cleaning a title

From a file or folder name marquee removes, in order:

- `[bracketed]` and `{braced}` tags (release groups, hashes, `[1080p]`);
- everything from the first "junk" token on: resolution (`1080p`, `2160p`, `4k`),
  source (`BluRay`, `WEB-DL`, `WEBRip`, `HDTV`, `REMUX`…), codecs (`x264`, `x265`,
  `HEVC`, `10bit`), audio (`DTS`, `DDP5.1`, `Atmos`…), editions (`REMASTERED`,
  `EXTENDED`, `UNRATED`, `IMAX`) and streaming-service tags (`NF`, `AMZN`, `DSNP`…);
- `.` and `_` used as spaces.

A **year** is `(2010)`, or a bare 19xx/20xx before the junk. Titles that *are*
numbers keep them: `1917 (2019)`, `2001 A Space Odyssey (1968)`,
`Blade Runner 2049 (2017)`, `2012 (2009)`.

A **TMDB id tag** skips the search entirely: `[tmdbid-949]`, `{tmdb-949}`, in the
file or folder name.

## Movies

Works:

```
Inception (2010)/Inception (2010).mkv                    → Inception (2010)
The Matrix (1999)/The Matrix (1999) - 1080p.mkv          → The Matrix (1999)
Alien (1979)/movie.mkv                                   → Alien (1979)   (folder wins)
Heat (1995) [tmdbid-949]/Heat (1995).mkv                 → Heat (1995), TMDB 949
The.Dark.Knight.2008.1080p.BluRay.x264-GRP.mkv           → The Dark Knight (2008)
Mad_Max_Fury_Road_2015_720p.mp4                          → Mad Max Fury Road (2015)
[YTS.MX] Interstellar (2014) [1080p].mp4                 → Interstellar (2014)
Some.Movie.2010.1080p-GRP/grp-sm-1080p.mkv               → Some Movie (2010)  (release folder)
Action/Die Hard (1988).mkv                               → Die Hard (1988)
Kill Bill (2003)/Kill Bill (2003) - cd1.avi              → Kill Bill (2003)  (cd/disc/part N = same movie)
Inception (2010)/Inception (2010) - 4K.mkv               → second version of the same movie
```

Rules:

- A folder **with a year** names the movie (Jellyfin layout, scene release folder).
- A folder **without** a year is treated as a category (`Action/`), so the file
  name is used.
- Several files that resolve to the same title + year (or TMDB id) are versions of
  one movie; the largest plays by default.

Doesn't work well:

- `Die Hard.mkv` with no year anywhere: it's found, but TMDB matching is less sure
  (use "Fix match…" if it picks the wrong one).
- A bare number with nothing else (`Show/05.mkv` in a movies or mixed library) is
  read as a movie called "05".

## TV shows

### Episode numbers in the file name

```
Breaking Bad S01E02.mkv           S01E02, s1e2, S01.E02, S01 E02, Show_S01E02_720p
Friends 1x02 The One with….avi    1x02
Show Season 1 Episode 4.mkv       Season N Episode M
Show S01E01-E02.mkv               multi-episode: S01E01E02, S01E01-02, S01E01.E02, 10x17-18
Show S2024E05.mkv                 year-numbered seasons
[SubsPlease] Frieren - 05 (1080p) [A1B2C3D4].mkv    anime "Title - NN", with v2 and S2 forms
[Group] One Piece - 1071 [1080p].mkv                absolute numbers up to 4 digits
Show/Season 3/05 - The Title.mkv  a bare leading number inside a season folder
Show/S03/Episode 5.mkv            Episode N / Ep N / E07 inside a season folder
Show/Show - Episode 12 - Title.mkv
```

The text after the episode number becomes the episode title until TMDB has one
(`Show - S01E01 - Pilot.mkv` → "Pilot").

### Which folder is the show

In a `tv` library, and in a `mixed` library inside a folder called `Shows`, `TV`,
`TV Shows`, `Series`, `Anime`, `Cartoons` or `Television`, **the first folder is the
show**, and every folder below it belongs to that show:

```
Breaking Bad (2008)/Season 01/Breaking Bad - S01E01 - Pilot.mkv
Chainsaw Man/Chainsaw.Man.S01.Complete.2022.1080p.WEBRip/Chainsaw.Man.S01E05.mkv
Jujutsu Kaisen (2020)/Jujutsu Kaisen (2020)/Season 3/[Grp] Jujutsu Kaisen Shimetsu Kaiyuu - 01.mkv
Hunter x Hunter (2011)/[Grp] Hunter x Hunter (2011) - Episodes 001-148/… S01E120.mkv
Mahou Shoujo Madoka Magica/[Grp]Puella Magi Madoka Magica_-_01.mkv    (folder name wins)
```

Exception: a sub-folder that starts with the show's name plus more words is a
**spin-off** with its own TMDB entry, and becomes its own show:
`Saiki Kusuo no Psi-nan/Saiki Kusuo no Psi-nan Kanketsu-hen/…`.

Outside such a folder (files loose in a `mixed` library), the show comes from the
folder above the season folder, or from the file name (`Lost.S01E01.mkv` → Lost).

### Seasons

The season comes from, in order: the file name (`S02E05` wins), then the deepest
folder below the show that names a season, then season 1.

Season folders that work:

```
Season 1   Season 01   S01   S1   Series 2   Staffel 2   Saison 2   Temporada 2
Specials   Special   Speicals                         → season 0
Attack on Titan Season 2                              → season 2 (show name + season)
Fleabag Season 1 (1080p x265 10bit)
Legion (2017) S02                                     → season 2
Justice League (2001) Season 1 S01 (1080p BluRay)
Frieren 2nd Season                                    → season 2
Saiki Kusuo no Psi-nan 2                              → season 2 (show name + number)
```

A folder naming a **range** is a whole-show pack, not a season:
`The Sopranos (1999) Season 1-6 S01-S06 (1080p)`, `Legion (2017) S01-S03`.
The show name is taken from it (`The Sopranos`), and the seasons come from below.

**Absolute numbering**: when a season folder's files continue the count from the
previous season (`Attack on Titan Season 2/… - 26.mkv` … `- 37.mkv`), they are
renumbered from 1 within that season. A season that's only missing its first few
episodes (3–7 of 12) is left alone. Files named `S02E05` are never renumbered.

### Doesn't work

```
S01E01.mkv                                    no show name anywhere → unknown
The.Daily.Show.2024.01.05.mkv                 date-based episodes are not supported yet
Show/Season 4/Show Season 4 - Finale 1.mkv    no episode number → unknown
Show/Season 1/Show.101.mkv                    "101" = S01E01 compact form is not read
Show/Season 1/Show Part 3.mkv                 "Part N" is not an episode number
Some Show - 05.mkv   (loose in a mixed library, no [Group] tag or season folder)
                                              → read as a movie; put it in a show folder
Concert 1920x1080.mkv                         deliberately not "19x1080"
```

Rename these (e.g. `Show - S04E29 - Finale Part 1.mkv`) or move them into a show
folder. `marquee list unknown` shows everything the parser couldn't place.

## Mixed libraries

A `mixed` folder holds both. Inside a `Movies`/`Films` folder everything is a movie;
inside a `Shows`/`TV`/`Series`/`Anime` folder, everything is TV (see above).
Elsewhere, each file is tried as an episode first and as a movie otherwise, but
only **strong** episode patterns (`S01E02`, `1x02`, `Season N Episode M`) count on
their own; weak ones (`- 05`, `Ep 5`, a leading number) need a season folder or a
fansub `[Group]` tag. That keeps `Jackass - 2 (2006).mkv` a movie.

## When the parser changes

Files are normally only parsed when new or changed. When a marquee update improves
the parser, `parse::VERSION` is bumped and the next scan re-reads every file once,
moves files to the right show/season, keeps their watch progress, and removes
show/movie rows nothing points at any more.
