//! A person's whole career, from The Movie Database.
//!
//! A Jellyfin server knows a person's work only as far as its libraries hold it, and its API has
//! no route to its own metadata providers. What it does keep is the person's TMDB id, so the
//! Filmography page asks TMDB for the rest: one request per person, answered here as the
//! departments the page draws ([`CreditGroup`]). A title the library holds is named by that
//! item's own identity, so the page's availability join finds it; the others are named by an id
//! no library item has, and drawn with TMDB's poster ([`sized_poster`], fetched without the
//! server, which has no way to pass a picture on).
//!
//! The key is the build's (`TMDB_API_KEY` in the build's environment). A build without one asks
//! TMDB nothing and the page has no Filmography, as before.

use plx_plex::plex::discover::{Credit, CreditGroup, CreditItem};
use plx_plex::plex::ArtFetch;
use serde::Deserialize;
use std::collections::HashMap;

/// The build's TMDB key; `None` when the build was given none.
pub const API_KEY: Option<&str> = option_env!("TMDB_API_KEY");

const HOST: &str = "https://api.themoviedb.org";
/// Where TMDB serves its pictures: this, a width, and the picture's own path.
const IMAGES: &str = "https://image.tmdb.org/t/p/";
/// The poster widths TMDB serves, smallest first.
const WIDTHS: [i64; 6] = [92, 154, 185, 342, 500, 780];

/// A person's film and television credits, titles in `language` where TMDB has them.
pub fn combined_credits_url(tmdb_person_id: &str, key: &str, language: &str) -> String {
    use plx_plex::plex::urlenc_str as enc;
    // A bare `pt` is Brazilian on TMDB; the app's Portuguese is European.
    let language = if language == "pt" { "pt-PT" } else { language };
    format!("{HOST}/3/person/{}/combined_credits?api_key={}&language={}", enc(tmdb_person_id), enc(key), enc(language))
}

/// Is `url` one of TMDB's pictures. It is not the only address outside the seated server that is
/// fetched: a user's avatar under their own server's address is another ([`super::paths::is_user_image_url`]).
pub fn is_image(url: &str) -> bool {
    url.starts_with(IMAGES)
}

/// A TMDB picture at the width it is drawn: the smallest TMDB serves that is at least `w` wide,
/// its largest poster past that. `None` for any other address.
pub fn sized_poster(url: &str, w: i64) -> Option<String> {
    let (_, path) = url.strip_prefix(IMAGES)?.split_once('/')?;
    let width = WIDTHS.iter().copied().find(|&s| s >= w).unwrap_or(780);
    Some(format!("{IMAGES}w{width}/{path}"))
}

/// A picture's bytes at its own address (a TMDB poster, or a user's avatar under their server's),
/// fetched like the server's artwork (no time limit while it arrives, no larger than the disk
/// cache keeps) and without a credential.
pub fn fetch_image(url: &str) -> ArtFetch {
    use plx_net::net;
    match net::request(url, &[], "GET", None, net::BULK, false, Some(plx_os::imgcache::MAX_FILE), None) {
        Some(r) if (200..300).contains(&r.status) => ArtFetch::Bytes(r.body),
        Some(r) => ArtFetch::Status(r.status.into()),
        None => ArtFetch::NoResponse,
    }
}

/// `GET /3/person/{id}/combined_credits`.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct CombinedCredits {
    pub cast: Vec<Entry>,
    pub crew: Vec<Entry>,
}

/// One credit: a film (`title`, `release_date`) or a show (`name`, `first_air_date`), with the
/// character played (cast) or the department and job (crew), and its poster's path.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Entry {
    pub id: i64,
    pub media_type: String,
    pub title: Option<String>,
    pub name: Option<String>,
    pub release_date: Option<String>,
    pub first_air_date: Option<String>,
    pub character: Option<String>,
    pub department: Option<String>,
    pub job: Option<String>,
    pub poster_path: Option<String>,
}

impl Entry {
    fn is_show(&self) -> bool {
        self.media_type == "tv"
    }
    fn year(&self) -> i64 {
        let date = if self.is_show() { &self.first_air_date } else { &self.release_date };
        date.as_deref().and_then(|d| d.get(..4)).and_then(|y| y.parse().ok()).unwrap_or(0)
    }
    /// The poster's address, or empty when TMDB has none.
    fn poster(&self) -> String {
        self.poster_path
            .as_deref()
            .filter(|p| p.len() > 1 && p.starts_with('/') && !p.contains(['?', '#']))
            .map_or_else(String::new, |p| format!("{IMAGES}original{p}"))
    }
}

/// A library item that is one of the person's titles: what TMDB calls it, and what the page
/// needs to open it and draw it.
pub struct Held {
    pub is_show: bool,
    pub tmdb_id: String,
    /// The item's identity in the model (`Metadata::guid`), which the availability join reads.
    pub guid: String,
    pub thumb: String,
}

/// The departments of a career, larger before smaller: the cast credits as `Acting`, the crew
/// credits under TMDB's own department names. A title credited twice in one department is one
/// row naming both parts.
pub fn groups(credits: CombinedCredits, held: &[Held]) -> Vec<CreditGroup> {
    let held: HashMap<(bool, &str), &Held> = held.iter().map(|h| ((h.is_show, h.tmdb_id.as_str()), h)).collect();
    let mut out: Vec<CreditGroup> = Vec::new();
    let cast = credits.cast.into_iter().map(|mut e| (Some("Acting".to_string()), e.character.take(), e));
    let crew = credits.crew.into_iter().map(|mut e| (e.department.take(), e.job.take(), e));
    for (department, role, e) in cast.chain(crew) {
        let title = if e.is_show() { &e.name } else { &e.title };
        let Some(title) = title.clone().filter(|t| !t.is_empty() && (e.is_show() || e.media_type == "movie")) else { continue };
        let id = e.id.to_string();
        let (rating_key, thumb) = match held.get(&(e.is_show(), id.as_str())) {
            Some(h) => (h.guid.clone(), h.thumb.clone()),
            None => (format!("tmdb-{}-{id}", e.media_type), e.poster()),
        };
        let department = department.filter(|d| !d.is_empty()).unwrap_or_else(|| "Crew".to_string());
        let role = role.unwrap_or_default();
        let group = match out.iter().position(|g| g.title == department) {
            Some(i) => &mut out[i],
            None => {
                out.push(CreditGroup { kind: department.to_ascii_lowercase(), title: department, ..Default::default() });
                out.last_mut().expect("just pushed")
            }
        };
        match group.credits.iter_mut().find(|c| c.item.as_ref().is_some_and(|i| i.rating_key == rating_key)) {
            Some(c) if role.is_empty() || c.role.split(", ").any(|r| r == role) => {}
            Some(c) if c.role.is_empty() => c.role = role,
            Some(c) => c.role = format!("{}, {role}", c.role),
            None => group.credits.push(Credit {
                order: group.credits.len() as i64,
                role,
                item: Some(CreditItem {
                    kind: if e.is_show() { "show" } else { "movie" }.into(),
                    title,
                    year: e.year(),
                    rating_key,
                    thumb,
                    ..Default::default()
                }),
            }),
        }
    }
    for g in &mut out {
        g.size = g.credits.len() as i64;
    }
    // Stable: the cast stays ahead of a crew department of the same size.
    out.sort_by_key(|g| std::cmp::Reverse(g.size));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const CREDITS: &str = r#"{"cast":[
        {"id":10,"media_type":"movie","title":"Held Film","release_date":"2019-05-01","character":"Ana"},
        {"id":10,"media_type":"tv","name":"Same Number Show","first_air_date":"2021-01-01","character":"Self","poster_path":"/show.jpg"},
        {"id":11,"media_type":"movie","title":"Twice","release_date":"","character":"Twin A","poster_path":"bad.jpg"},
        {"id":11,"media_type":"movie","title":"Twice","release_date":"","character":"Twin B"},
        {"id":12,"media_type":"movie","title":"","character":"Nobody"}],
      "crew":[
        {"id":10,"media_type":"movie","title":"Held Film","release_date":"2019-05-01","department":"Directing","job":"Director"},
        {"id":13,"media_type":"movie","title":"Sound Work","department":"Sound","job":"Composer"}]}"#;

    #[test]
    fn a_career_is_grouped_by_department_and_held_titles_carry_the_library_identity() {
        let credits: CombinedCredits = serde_json::from_str(CREDITS).unwrap();
        let held = [Held { is_show: false, tmdb_id: "10".into(), guid: "imdb://tt1".into(), thumb: "/Items/a/Images/Primary".into() }];
        let g = groups(credits, &held);
        assert_eq!(g.iter().map(|g| (g.kind.as_str(), g.size)).collect::<Vec<_>>(), [("acting", 3), ("directing", 1), ("sound", 1)]);
        let row = |g: &CreditGroup, i: usize| {
            let c = &g.credits[i];
            let it = c.item.as_ref().unwrap();
            (it.title.clone(), it.kind.clone(), it.year, it.rating_key.clone(), it.thumb.clone(), c.role.clone())
        };
        assert_eq!(row(&g[0], 0), ("Held Film".into(), "movie".into(), 2019, "imdb://tt1".into(), "/Items/a/Images/Primary".into(), "Ana".into()));
        // A show with the film's TMDB number is another title, and not the held one.
        assert_eq!(row(&g[0], 1), ("Same Number Show".into(), "show".into(), 2021, "tmdb-tv-10".into(), "https://image.tmdb.org/t/p/original/show.jpg".into(), "Self".into()));
        assert_eq!(row(&g[0], 2), ("Twice".into(), "movie".into(), 0, "tmdb-movie-11".into(), String::new(), "Twin A, Twin B".into()));
        assert_eq!(row(&g[1], 0).3, "imdb://tt1");
        assert_eq!(row(&g[2], 0).5, "Composer");
    }

    #[test]
    fn a_poster_is_asked_for_at_the_width_drawn() {
        let url = "https://image.tmdb.org/t/p/original/show.jpg";
        assert!(is_image(url));
        assert_eq!(sized_poster(url, 300).as_deref(), Some("https://image.tmdb.org/t/p/w342/show.jpg"));
        assert_eq!(sized_poster(url, 92).as_deref(), Some("https://image.tmdb.org/t/p/w92/show.jpg"));
        assert_eq!(sized_poster(url, 4000).as_deref(), Some("https://image.tmdb.org/t/p/w780/show.jpg"));
        assert_eq!(sized_poster("/Items/a/Images/Primary", 300), None);
        assert!(!is_image("https://image.tmdb.org.example/t/p/w92/x.jpg"));
    }

    #[test]
    fn the_request_names_european_portuguese() {
        assert_eq!(combined_credits_url("31", "k y", "pt"), "https://api.themoviedb.org/3/person/31/combined_credits?api_key=k%20y&language=pt-PT");
        assert!(combined_credits_url("31", "k", "de").ends_with("&language=de"));
    }
}
