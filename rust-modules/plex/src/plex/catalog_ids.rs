use super::models::Metadata;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CatalogIds {
    pub plex: Option<String>,
    pub imdb: Option<String>,
    pub tmdb: Option<String>,
    pub tvdb: Option<String>,
}

#[derive(Clone, Copy)]
enum Namespace {
    Imdb,
    Tmdb,
    Tvdb,
}

impl CatalogIds {
    pub fn of(item: &Metadata) -> CatalogIds {
        let mut ids = CatalogIds {
            plex: item.guid.starts_with("plex://").then(|| item.guid.clone()),
            ..CatalogIds::default()
        };
        for guid in &item.guids {
            if let Some((namespace, value)) = modern_id(&guid.id) {
                ids.fill(namespace, value);
            }
        }
        if let Some((namespace, value)) = legacy_id(&item.guid) {
            ids.fill(namespace, value);
        }
        ids
    }

    pub fn from_untrusted(plex: Option<&str>, imdb_id: Option<&str>, tmdb_id: Option<&str>, tvdb_id: Option<&str>) -> CatalogIds {
        CatalogIds {
            plex: plex.filter(|guid| is_plex_guid(guid)).map(str::to_owned),
            imdb: imdb_id.and_then(imdb),
            tmdb: tmdb_id.and_then(decimal),
            tvdb: tvdb_id.and_then(decimal),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.plex.is_none() && !self.has_catalogue_id()
    }

    pub fn has_catalogue_id(&self) -> bool {
        self.imdb.is_some() || self.tmdb.is_some() || self.tvdb.is_some()
    }

    pub fn shares_an_id(&self, other: &CatalogIds) -> bool {
        self.pairs(other).any(|(mine, theirs)| matches!((mine, theirs), (Some(a), Some(b)) if a == b))
    }

    pub fn contradicts(&self, other: &CatalogIds) -> bool {
        self.pairs(other).any(|(mine, theirs)| matches!((mine, theirs), (Some(a), Some(b)) if a != b))
    }

    pub fn legacy_prefixes(&self) -> Vec<String> {
        [
            ("com.plexapp.agents.imdb", &self.imdb),
            ("com.plexapp.agents.themoviedb", &self.tmdb),
            ("com.plexapp.agents.thetvdb", &self.tvdb),
        ]
        .into_iter()
        .filter_map(|(agent, id)| id.as_ref().map(|id| format!("{agent}://{id}?")))
        .collect()
    }

    fn pairs<'a>(&'a self, other: &'a CatalogIds) -> impl Iterator<Item = (&'a Option<String>, &'a Option<String>)> {
        [(&self.imdb, &other.imdb), (&self.tmdb, &other.tmdb), (&self.tvdb, &other.tvdb)].into_iter()
    }

    fn fill(&mut self, namespace: Namespace, value: String) {
        let slot = match namespace {
            Namespace::Imdb => &mut self.imdb,
            Namespace::Tmdb => &mut self.tmdb,
            Namespace::Tvdb => &mut self.tvdb,
        };
        slot.get_or_insert(value);
    }
}

fn modern_id(id: &str) -> Option<(Namespace, String)> {
    let (scheme, value) = id.split_once("://")?;
    match scheme {
        "imdb" => imdb(value).map(|value| (Namespace::Imdb, value)),
        "tmdb" => decimal(value).map(|value| (Namespace::Tmdb, value)),
        "tvdb" => decimal(value).map(|value| (Namespace::Tvdb, value)),
        _ => None,
    }
}

fn legacy_id(guid: &str) -> Option<(Namespace, String)> {
    let (scheme, rest) = guid.split_once("://")?;
    let value = rest.split_once('?').map_or(rest, |(value, _)| value);
    match scheme {
        "com.plexapp.agents.imdb" => imdb(value).map(|value| (Namespace::Imdb, value)),
        "com.plexapp.agents.themoviedb" => decimal(value).map(|value| (Namespace::Tmdb, value)),
        "com.plexapp.agents.thetvdb" => decimal(value).map(|value| (Namespace::Tvdb, value)),
        _ => None,
    }
}

fn is_plex_guid(guid: &str) -> bool {
    let Some((kind, hex)) = guid.strip_prefix("plex://").and_then(|rest| rest.split_once('/')) else {
        return false;
    };
    matches!(kind, "movie" | "show" | "season" | "episode") && hex.len() == 24 && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn imdb(value: &str) -> Option<String> {
    let digits = value.get(2..).filter(|_| value.get(..2).is_some_and(|prefix| prefix.eq_ignore_ascii_case("tt")))?;
    decimal(digits).map(|digits| format!("tt{digits}"))
}

fn decimal(value: &str) -> Option<String> {
    (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())).then(|| value.to_owned())
}

#[cfg(test)]
#[path = "catalog_ids_tests.rs"]
mod tests;
