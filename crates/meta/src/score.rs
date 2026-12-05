//! Choosing a TMDB search result. Pure functions; results arrive popularity-sorted.

use marquee_core::parse::clean::normalize;

#[derive(Debug, Clone)]
pub struct Candidate {
    pub id: u32,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<u16>,
}

/// Accept threshold. An exact title with a non-conflicting year scores >= 1.0;
/// a near title needs the year to back it up.
const ACCEPT: f64 = 0.9;

fn strip_article(s: &str) -> &str {
    for a in ["the ", "a ", "an "] {
        if let Some(rest) = s.strip_prefix(a) {
            return rest;
        }
    }
    s
}

/// 1.0 for an exact (normalized, article-insensitive) match; 0.95 when the query
/// equals the candidate's main title before a subtitle ("Frieren" vs "Frieren:
/// Beyond Journey's End"); otherwise a containment / word-overlap score of at most 0.7.
pub fn title_similarity(a: &str, b: &str) -> f64 {
    let exact = exact_similarity(a, b);
    if exact < 1.0
        && let Some(main) = b
            .split(": ")
            .next()
            .filter(|m| m.len() < b.len())
            .or_else(|| b.split(" - ").next().filter(|m| m.len() < b.len()))
        && exact_similarity(a, main) == 1.0
    {
        return 0.95;
    }
    exact
}

fn exact_similarity(a: &str, b: &str) -> f64 {
    let (na, nb) = (normalize(a), normalize(b));
    let (sa, sb) = (strip_article(&na), strip_article(&nb));
    if sa.is_empty() || sb.is_empty() {
        return 0.0;
    }
    if sa == sb {
        return 1.0;
    }
    let wa: Vec<&str> = sa.split(' ').collect();
    let wb: Vec<&str> = sb.split(' ').collect();
    let common = wa.iter().filter(|w| wb.contains(w)).count() as f64;
    let jaccard = common / (wa.len() + wb.len()) as f64 * 2.0; // Dice coefficient
    let contains = if sa.contains(sb) || sb.contains(sa) { 0.7 } else { 0.0 };
    (jaccard * 0.7).max(contains)
}

pub fn score(query: &str, year: Option<u16>, c: &Candidate) -> f64 {
    let title =
        title_similarity(query, &c.title).max(c.original_title.as_deref().map_or(0.0, |o| title_similarity(query, o)));
    let year_score = match (year, c.year) {
        (Some(q), Some(y)) if q == y => 0.3,
        (Some(q), Some(y)) if q.abs_diff(y) == 1 => 0.15, // festival vs. release year
        (Some(_), Some(_)) => -0.5,
        _ => 0.0,
    };
    title + year_score
}

/// Best acceptable candidate. Earlier (more popular) results win ties.
pub fn pick(query: &str, year: Option<u16>, candidates: &[Candidate]) -> Option<u32> {
    let mut best: Option<(f64, u32)> = None;
    for (i, c) in candidates.iter().enumerate().take(20) {
        let s = score(query, year, c) - i as f64 * 0.001;
        if best.is_none_or(|(b, _)| s > b) {
            best = Some((s, c.id));
        }
    }
    best.filter(|(s, _)| *s >= ACCEPT).map(|(_, id)| id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(id: u32, title: &str, year: Option<u16>) -> Candidate {
        Candidate { id, title: title.into(), original_title: None, year }
    }

    #[test]
    fn exact_title_and_year() {
        let cands = [c(1, "Dune", Some(1984)), c(2, "Dune", Some(2021)), c(3, "Dune: Part Two", Some(2024))];
        assert_eq!(pick("Dune", Some(2021), &cands), Some(2));
        assert_eq!(pick("Dune", Some(1984), &cands), Some(1));
        // No year: most popular exact title.
        assert_eq!(pick("Dune", None, &cands), Some(1));
        assert_eq!(pick("Dune Part Two", Some(2024), &cands), Some(3));
    }

    #[test]
    fn punctuation_and_articles() {
        assert_eq!(
            pick(
                "Spider Man Into the Spider Verse",
                Some(2018),
                &[c(9, "Spider-Man: Into the Spider-Verse", Some(2018))]
            ),
            Some(9)
        );
        assert_eq!(pick("Matrix", Some(1999), &[c(603, "The Matrix", Some(1999))]), Some(603));
        assert_eq!(pick("Fast and Furious", Some(2009), &[c(5, "Fast & Furious", Some(2009))]), Some(5));
    }

    #[test]
    fn original_title_counts() {
        let cand = Candidate {
            id: 7,
            title: "Spirited Away".into(),
            original_title: Some("Sen to Chihiro no Kamikakushi".into()),
            year: Some(2001),
        };
        assert_eq!(pick("Sen to Chihiro no Kamikakushi", Some(2001), &[cand]), Some(7));
    }

    #[test]
    fn year_off_by_one_ok_but_wrong_year_rejected() {
        assert_eq!(pick("Parasite", Some(2020), &[c(1, "Parasite", Some(2019))]), Some(1));
        assert_eq!(pick("Parasite", Some(1982), &[c(1, "Parasite", Some(2019))]), None);
    }

    #[test]
    fn partial_titles_need_the_year() {
        // Filename dropped the subtitle: containment + exact year passes.
        assert_eq!(
            pick("Mission Impossible Fallout", Some(2018), &[c(1, "Mission: Impossible - Fallout", Some(2018))]),
            Some(1)
        );
        assert_eq!(
            pick(
                "Borat",
                Some(2006),
                &[c(
                    2,
                    "Borat: Cultural Learnings of America for Make Benefit Glorious Nation of Kazakhstan",
                    Some(2006)
                )]
            ),
            Some(2)
        );
        // Main title before the subtitle is enough even without a year...
        assert_eq!(pick("Borat", None, &[c(2, "Borat: Cultural Learnings of America", Some(2006))]), Some(2));
        assert_eq!(pick("Frieren", None, &[c(3, "Frieren: Beyond Journey's End", Some(2023))]), Some(3));
        // ...but an exact title still beats a subtitle match, and a wrong year still rejects.
        assert_eq!(pick("Alien", None, &[c(4, "Alien: Romulus", Some(2024)), c(5, "Alien", Some(1979))]), Some(5));
        assert_eq!(pick("Frieren", Some(1990), &[c(3, "Frieren: Beyond Journey's End", Some(2023))]), None);
        // A mere substring that isn't the main title needs the year.
        assert_eq!(pick("Kazakhstan", None, &[c(2, "Borat: Cultural Learnings for Kazakhstan", Some(2006))]), None);
    }

    #[test]
    fn junk_rejected() {
        assert_eq!(pick("random clip xyz", None, &[c(1, "Random Hearts", Some(1999))]), None);
        assert_eq!(pick("anything", None, &[]), None);
    }
}
