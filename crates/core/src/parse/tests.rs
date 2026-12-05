use std::path::Path;

use super::clean::{clean_title, normalize, sort_key, tmdb_hint};
use super::*;
use LibraryKind::{Mixed, Movies, Tv};

#[track_caller]
fn movie(kind: LibraryKind, path: &str, title: &str, year: Option<u16>) {
    match parse(Path::new(path), kind) {
        Parsed::Movie(m) => {
            assert_eq!((m.title.as_str(), m.year), (title, year), "path: {path}");
        }
        other => panic!("{path}: expected movie, got {other:?}"),
    }
}

#[track_caller]
fn ep(kind: LibraryKind, path: &str, show: &str, season: u32, episodes: &[u32]) -> EpisodeGuess {
    match parse(Path::new(path), kind) {
        Parsed::Episode(e) => {
            assert_eq!((e.show.as_str(), e.season, e.episodes.as_slice()), (show, season, episodes), "path: {path}");
            e
        }
        other => panic!("{path}: expected episode, got {other:?}"),
    }
}

#[track_caller]
fn unknown(kind: LibraryKind, path: &str) {
    assert_eq!(parse(Path::new(path), kind), Parsed::Unknown, "path: {path}");
}

// ------------------------------------------------------------------ movies

#[test]
fn movies_jellyfin_layout() {
    movie(Movies, "Inception (2010)/Inception (2010).mkv", "Inception", Some(2010));
    movie(Movies, "The Matrix (1999)/The Matrix (1999) - 1080p.mkv", "The Matrix", Some(1999));
    movie(Movies, "Alien (1979)/movie.mkv", "Alien", Some(1979));
    movie(Movies, "Heat (1995) [tmdbid-949]/Heat (1995).mkv", "Heat", Some(1995));
    movie(Movies, "Amélie (2001)/Amélie (2001).mkv", "Amélie", Some(2001));
    movie(Movies, "Se7en (1995)/Se7en.1995.REMASTERED.1080p.BluRay.mkv", "Se7en", Some(1995));
}

#[test]
fn movies_scene_names() {
    movie(Movies, "The.Dark.Knight.2008.1080p.BluRay.x264-GRP.mkv", "The Dark Knight", Some(2008));
    movie(Movies, "Mad_Max_Fury_Road_2015_720p.mp4", "Mad Max Fury Road", Some(2015));
    movie(Movies, "Dune.Part.Two.2024.2160p.WEB-DL.DDP5.1.Atmos.DV.HDR.H.265-FLUX.mkv", "Dune Part Two", Some(2024));
    movie(Movies, "Parasite.2019.KOREAN.1080p.BluRay.x264.mkv", "Parasite", Some(2019));
    movie(Movies, "Arrival 2016 1080p WEBRip x265.mkv", "Arrival", Some(2016));
    movie(Movies, "[YTS.MX] Interstellar (2014) [1080p].mp4", "Interstellar", Some(2014));
    movie(Movies, "Oppenheimer.2023.IMAX.2160p.mkv", "Oppenheimer", Some(2023));
    movie(Movies, "Some.Movie.2010.1080p-GRP/grp-sm-1080p.mkv", "Some Movie", Some(2010));
    movie(Movies, "Zodiac.Directors.Cut.2007.1080p.mkv", "Zodiac Directors Cut", Some(2007));
}

#[test]
fn movies_with_years_in_title() {
    movie(Movies, "2001 A Space Odyssey (1968)/2001 A Space Odyssey (1968).mkv", "2001 A Space Odyssey", Some(1968));
    movie(Movies, "2001.A.Space.Odyssey.1968.1080p.BluRay.mkv", "2001 A Space Odyssey", Some(1968));
    movie(Movies, "Blade Runner 2049 (2017)/Blade Runner 2049 (2017).mkv", "Blade Runner 2049", Some(2017));
    movie(Movies, "Blade.Runner.2049.2017.2160p.UHD.mkv", "Blade Runner 2049", Some(2017));
    movie(Movies, "1917 (2019).mkv", "1917", Some(2019));
    movie(Movies, "1917.2019.1080p.mkv", "1917", Some(2019));
    movie(Movies, "1917.1080p.mkv", "1917", None);
    movie(Movies, "2012 (2009)/2012.mkv", "2012", Some(2009));
    movie(Movies, "Escape from New York 1997 (1981).mkv", "Escape from New York 1997", Some(1981));
}

#[test]
fn movies_without_year_and_category_folders() {
    movie(Movies, "Die Hard.mkv", "Die Hard", None);
    movie(Movies, "Action/Die Hard.mkv", "Die Hard", None);
    movie(Movies, "Action/Die Hard (1988).mkv", "Die Hard", Some(1988));
    movie(Movies, "Mr. Nobody (2009).mkv", "Mr. Nobody", Some(2009));
}

#[test]
fn movies_multi_part() {
    movie(Movies, "Kill Bill (2003)/Kill Bill (2003) - cd1.avi", "Kill Bill", Some(2003));
    movie(Movies, "Lord.of.the.Rings.2001.part2.mkv", "Lord of the Rings", Some(2001));
    movie(Movies, "Gone With the Wind (1939) - Disc 2.mkv", "Gone With the Wind", Some(1939));
}

#[test]
fn movies_library_never_yields_episodes() {
    movie(Movies, "Alien 3 (1992)/Alien 3 (1992).mkv", "Alien 3", Some(1992));
    movie(Movies, "Ocean's Eleven (2001).mkv", "Ocean's Eleven", Some(2001));
}

#[test]
fn tmdb_tags() {
    assert_eq!(tmdb_hint("Heat (1995) [tmdbid-949]"), Some(949));
    assert_eq!(tmdb_hint("Heat (1995) {tmdb-949}"), Some(949));
    assert_eq!(tmdb_hint("Heat (1995) [imdbid-tt0113277]"), None);
    let Parsed::Movie(m) = parse(Path::new("Heat (1995) [tmdbid-949]/Heat.mkv"), Movies) else { panic!() };
    assert_eq!(m.tmdb_id, Some(949));
}

// ------------------------------------------------------------------ tv

#[test]
fn tv_jellyfin_layout() {
    let e = ep(Tv, "Breaking Bad/Season 01/Breaking Bad S01E02.mkv", "Breaking Bad", 1, &[2]);
    assert_eq!(e.show_dir.as_deref(), Some(Path::new("Breaking Bad")));
    ep(Tv, "The Office (US)/Season 2/The Office (US) - S02E05 - Halloween.mkv", "The Office (US)", 2, &[5]);
    let e = ep(Tv, "Doctor Who (2005)/Season 1/Doctor Who (2005) - S01E01 - Rose.mkv", "Doctor Who", 1, &[1]);
    assert_eq!(e.show_year, Some(2005));
    assert_eq!(e.title.as_deref(), Some("Rose"));
}

#[test]
fn tv_scene_names() {
    let e = ep(Tv, "Breaking.Bad.S05E14.Ozymandias.1080p.WEB-DL.DD5.1.H.264.mkv", "Breaking Bad", 5, &[14]);
    assert_eq!(e.title.as_deref(), Some("Ozymandias"));
    let e = ep(Tv, "the.expanse.s03e05.720p.hdtv.x264.mkv", "the expanse", 3, &[5]);
    assert_eq!(e.title, None);
    ep(Tv, "Severance.S02E01.HDR.2160p.WEB.H265-GRP.mkv", "Severance", 2, &[1]);
    let e = ep(Tv, "Doctor.Who.2005.S01E01.mkv", "Doctor Who", 1, &[1]);
    assert_eq!(e.show_year, Some(2005));
    ep(Tv, "Show_Name_S01E02_720p.mkv", "Show Name", 1, &[2]);
    ep(Tv, "Show Name - s1e2.mkv", "Show Name", 1, &[2]);
    ep(Tv, "Show.Name.S01.E02.mkv", "Show Name", 1, &[2]);
    ep(Tv, "Show Name S2024E05.mkv", "Show Name", 2024, &[5]);
}

#[test]
fn tv_release_folder_names_show() {
    ep(Tv, "Fargo.S01.1080p.BluRay-GRP/fargo.s01e03.mkv", "Fargo", 1, &[3]);
    ep(Tv, "Show/Show.S01.1080p.WEB/show.s01e03.mkv", "Show", 1, &[3]);
}

#[test]
fn tv_nxnn() {
    ep(Tv, "Friends 1x02 The One with the Sonogram.avi", "Friends", 1, &[2]);
    ep(Tv, "Friends - 10x17-18 - The Last One.avi", "Friends", 10, &[17, 18]);
    ep(Tv, "friends.1x02.avi", "friends", 1, &[2]);
    // Resolution is not NxNN.
    unknown(Tv, "Concert 1920x1080.mkv");
}

#[test]
fn tv_multi_episode() {
    ep(Tv, "Show/Season 1/Show S01E01-E02.mkv", "Show", 1, &[1, 2]);
    ep(Tv, "Show/Season 1/Show S01E01E02.mkv", "Show", 1, &[1, 2]);
    ep(Tv, "Show/Season 1/Show S01E01-E03.mkv", "Show", 1, &[1, 2, 3]);
    ep(Tv, "Show/Season 1/Show S01E01-02.mkv", "Show", 1, &[1, 2]);
    ep(Tv, "Show/Season 1/Show.S01E01.E02.mkv", "Show", 1, &[1, 2]);
    // "-720p" after an episode must not become a range.
    ep(Tv, "Show.S01E01-720p.mkv", "Show", 1, &[1]);
    // Title after a multi-episode file is dropped (ambiguous).
    let e = ep(Tv, "Show - S01E01-E02 - Pilot.mkv", "Show", 1, &[1, 2]);
    assert_eq!(e.title, None);
}

#[test]
fn tv_loose_variants() {
    ep(Tv, "Show/Season 3/05 - The Title.mkv", "Show", 3, &[5]);
    ep(Tv, "Show/Season 3/05.mkv", "Show", 3, &[5]);
    ep(Tv, "Show/S03/Episode 5.mkv", "Show", 3, &[5]);
    ep(Tv, "Show/Season 2/Show Ep 07.mkv", "Show", 2, &[7]);
    ep(Tv, "Show/Season 2/Show E07.mkv", "Show", 2, &[7]);
    ep(Tv, "Show/Show Season 1 Episode 4.mkv", "Show", 1, &[4]);
    ep(Tv, "Show/Show Ep 4.mkv", "Show", 1, &[4]);
    ep(Tv, "Show/Series 2/Show 2x04.mkv", "Show", 2, &[4]);
    // Filename season beats folder season.
    ep(Tv, "Show/Season 1/Show S02E01.mkv", "Show", 2, &[1]);
    // No show folder, no title before the episode token: can't name the show.
    unknown(Tv, "S01E01.mkv");
    // Season folder directly under the root falls back to the filename.
    ep(Tv, "Season 1/Lost S01E04.mkv", "Lost", 1, &[4]);
}

#[test]
fn tv_specials() {
    ep(Tv, "Show/Season 00/Show S00E01.mkv", "Show", 0, &[1]);
    ep(Tv, "Show/Specials/Show S00E03 - Christmas Special.mkv", "Show", 0, &[3]);
    ep(Tv, "Show/Specials/03 - Christmas Special.mkv", "Show", 0, &[3]);
    ep(Tv, "Show/Season 0/Show - 02.mkv", "Show", 0, &[2]);
    assert_eq!(season_from_dir("Specials"), Some(0));
    assert_eq!(season_from_dir("special"), Some(0));
    assert_eq!(season_from_dir("Season 00"), Some(0));
    assert_eq!(season_from_dir("Season 12 (2019)"), Some(12));
    assert_eq!(season_from_dir("S3"), Some(3));
    assert_eq!(season_from_dir("Seasonal"), None);
    assert_eq!(season_from_dir("Sherlock"), None);
}

#[test]
fn tv_anime() {
    let e = ep(Tv, "[SubsPlease] Frieren - 05 (1080p) [A1B2C3D4].mkv", "Frieren", 1, &[5]);
    assert_eq!(e.title, None);
    ep(Tv, "[Group] Show - 05 [1080p].mkv", "Show", 1, &[5]);
    ep(Tv, "Show/[Group] Show - 05 [1080p].mkv", "Show", 1, &[5]);
    ep(
        Tv,
        "[Erai-raws] Jujutsu Kaisen 2nd Season - 12 [1080p][Multiple Subtitle].mkv",
        "Jujutsu Kaisen 2nd Season",
        1,
        &[12],
    );
    ep(Tv, "[Group] Show S2 - 13v2 [720p].mkv", "Show", 2, &[13]);
    ep(Tv, "[Group] One Piece - 1071 [1080p].mkv", "One Piece", 1, &[1071]);
    ep(Tv, "Show/Season 2/[Group] Show - 03 [1080p].mkv", "Show", 2, &[3]);
    ep(Tv, "[Group] Show - S01E05 [1080p].mkv", "Show", 1, &[5]);
}

// ------------------------------------------------------------------ mixed

#[test]
fn mixed_library() {
    movie(Mixed, "Movies/Inception (2010)/Inception (2010).mkv", "Inception", Some(2010));
    ep(Mixed, "TV/Lost/Season 1/Lost S01E01.mkv", "Lost", 1, &[1]);
    ep(Mixed, "Lost.S01E01.mkv", "Lost", 1, &[1]);
    ep(Mixed, "[Group] Show - 05 [1080p].mkv", "Show", 1, &[5]);
    // A weak "- 2" without a fansub tag or season folder stays a movie.
    movie(Mixed, "Jackass - 2 (2006).mkv", "Jackass - 2", Some(2006));
    // A year after " - " is not an anime episode number.
    movie(Mixed, "[YTS] Movie - 2010 [1080p].mkv", "Movie", Some(2010));
}

// ------------------------------------------------------------------ helpers

#[test]
fn clean_title_edge_cases() {
    assert_eq!(clean_title("Mr. Robot"), ("Mr. Robot".into(), None));
    assert_eq!(clean_title("Movie Title - 2010"), ("Movie Title".into(), Some(2010)));
    assert_eq!(clean_title("(2010)"), ("".into(), Some(2010)));
    assert_eq!(clean_title("[tmdbid-123]"), ("".into(), None));
    assert_eq!(clean_title("Title [Director's Cut] (1999)"), ("Title".into(), Some(1999)));
}

#[test]
fn normalize_and_sort() {
    assert_eq!(normalize("The Lord of the Rings: The Fellowship"), "the lord of the rings the fellowship");
    assert_eq!(normalize("Fast & Furious"), normalize("Fast and Furious"));
    assert_eq!(normalize("Spider-Man"), "spider man");
    assert_eq!(sort_key("The Matrix"), "matrix");
    assert_eq!(sort_key("A Quiet Place"), "quiet place");
    assert_eq!(sort_key("The"), "the");
}

// ------------------------------------------------------- real-world folders

#[test]
fn season_folders_named_after_the_show() {
    let aot = "Shows/Attack On Titan";
    ep(Mixed, &format!("{aot}/Attack on Titan Season 1/[Group] Attack on Titan - 01.mkv"), "Attack On Titan", 1, &[1]);
    let e = ep(
        Mixed,
        &format!("{aot}/Attack on Titan Season 2/[Group] Attack on Titan - 26.mkv"),
        "Attack On Titan",
        2,
        &[26],
    );
    assert_eq!(e.show_dir.as_deref(), Some(Path::new(aot)));
    assert!(e.season_dir.is_some(), "bare numbers in a season folder may be absolute");
    ep(Mixed, "Shows/Fleabag (2016)/Fleabag Season 2   (1080p x265 10bit GRP)/Fleabag S02E03.mkv", "Fleabag", 2, &[3]);
    ep(
        Mixed,
        "Shows/Kaguya-sama_Love Is War/Kaguya Sama - Love Is War Season 03/[Subs] Kaguya-sama - 05.mkv",
        "Kaguya-sama Love Is War",
        3,
        &[5],
    );
    ep(
        Mixed,
        "Shows/Kaguya-sama_Love Is War/Kaguya Sama - Love Is War/[Subs] Kaguya-sama - 05.mkv",
        "Kaguya-sama Love Is War",
        1,
        &[5],
    );
    ep(
        Mixed,
        "Shows/Saiki Kusuo no Psi-nan/Saiki Kusuo no Psi-nan 2/[Subs] Saiki Kusuo no Psi-nan 2 - 04.mkv",
        "Saiki Kusuo no Psi-nan",
        2,
        &[4],
    );
    ep(
        Mixed,
        "Shows/Frieren Beyond Journey's End/Season 2/[Grp]Sousou no Frieren 2nd Season_-_01_(Dual Audio).mkv",
        "Frieren Beyond Journey's End",
        2,
        &[1],
    );
    ep(Mixed, "Shows/Mob Psycho 100/Season 2/[Grp]Mob Psycho 100 II_-_01_(Dual Audio).mkv", "Mob Psycho 100", 2, &[1]);
}

#[test]
fn season_tokens_and_whole_show_packs() {
    let legion = "Shows/Legion (2017) S01-S03 (1080p HULU WEB-DL x265 10bit EAC3 5.1 GRP)";
    let e =
        ep(Mixed, &format!("{legion}/Legion (2017) S02/Legion (2017) - S02E04 - Chapter 12.mkv"), "Legion", 2, &[4]);
    assert_eq!(e.show_year, Some(2017));
    assert_eq!(e.show_dir.as_deref(), Some(Path::new(legion)));
    ep(
        Mixed,
        "Shows/What If...? (2021)/What If… (2021) Season 2 S02 (1080p DSNP WEB-DL x265 HEVC 10bit EAC3 5.1 GRP)/What If… (2021) - S02E01.mkv",
        "What If ?",
        2,
        &[1],
    );
    ep(
        Mixed,
        "Shows/The Sopranos (1999) Season 1-6 S01-S06 (1080p BluRay x265 HEVC 10bit AAC 5.1 GRP)/Season 4/The Sopranos (1999) - S04E02.mkv",
        "The Sopranos",
        4,
        &[2],
    );
    ep(
        Mixed,
        "Shows/IT - Welcome to Derry - Season 1/IT - Welcome to Derry - S01E03.mkv",
        "IT - Welcome to Derry",
        1,
        &[3],
    );
    ep(
        Mixed,
        "Shows/Chainsaw man/Chainsaw.Man.S01.Complete.2022.1080p.WEBRip-GRP/Chainsaw.Man.S01E05.mkv",
        "Chainsaw man",
        1,
        &[5],
    );
    ep(
        Mixed,
        "Shows/Jujutsu Kaisen (2020)/Jujutsu Kaisen (2020)/Season 3/[Grp] Jujutsu Kaisen Shimetsu Kaiyuu Zenpen - 01.mkv",
        "Jujutsu Kaisen",
        3,
        &[1],
    );
    ep(
        Mixed,
        "Shows/Hunter x Hunter (2011)/[Grp] Hunter x Hunter (2011) - Episodes 001-148/[Grp] Hunter x Hunter (2011) - S01E120.mkv",
        "Hunter x Hunter",
        1,
        &[120],
    );
}

#[test]
fn specials_and_nested_folders_stay_in_the_show() {
    ep(Mixed, "Shows/K-On! (2007)/Speicals/[Group] K-On! - 03.mkv", "K-On!", 0, &[3]);
    ep(
        Mixed,
        "Shows/Re_ Zero - Starting Life in Another World (2016)/Specials/Break Time/Season 1/Re Zero Break Time - 04.mkv",
        "Re Zero - Starting Life in Another World",
        0,
        &[4],
    );
    ep(
        Mixed,
        "Shows/Mahou Shoujo Madoka Magica/[Grp]Puella Magi Madoka Magica_-_01_(Dual Audio).mkv",
        "Mahou Shoujo Madoka Magica",
        1,
        &[1],
    );
    ep(Mixed, "Shows/Adventure Time Distant Lands/Episode 2.mkv", "Adventure Time Distant Lands", 1, &[2]);
    ep(
        Tv,
        "Saiki Kusuo no Psi-nan/Saiki Kusuo no Psi-nan Kanketsu-hen/Saiki Kanketsu-hen - 01.mkv",
        "Saiki Kusuo no Psi-nan Kanketsu-hen",
        1,
        &[1],
    );
}

#[test]
fn season_in_folder_names() {
    use super::season_in_dir as s;
    assert_eq!(s("Attack on Titan Season 4"), Some(4));
    assert_eq!(s("Smiling Friends (2020) S01"), Some(1));
    assert_eq!(s("Justice League (2001) Season 1 S01 (1080p BluRay)"), Some(1));
    assert_eq!(s("Frieren 2nd Season"), Some(2));
    assert_eq!(s("Speicals"), Some(0));
    assert_eq!(s("Twin Peaks (1990) Season 1-3 S01-S03 (1080p)"), None);
    assert_eq!(s("Legion (2017) S01-S03 (1080p)"), None);
    assert_eq!(s("Fargo.S01E03"), None);
    assert_eq!(s("Seasons Greetings"), None);
}
