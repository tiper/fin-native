use super::catalog_ids::CatalogIds;
use super::client::{Client, QueryBuilder};
use super::library::{guid_filter_path, metadata_path, GuidKind, GuidLookupError};
use super::models::{MediaContainer, Metadata};

pub const TITLE_SEARCH_LIMIT: i64 = 50;
pub const TITLE_FALLBACK_CHECKS: usize = 5;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TitleIdentity {
    pub title: String,
    pub year: Option<i64>,
    pub ids: CatalogIds,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TitleQuery {
    Movie(TitleIdentity),
    Episode { show: TitleIdentity, season: i64, episode: i64, ids: CatalogIds },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoundBy {
    Id,
    Title,
}

pub struct TitleCopies {
    pub rows: Vec<Metadata>,
    pub route: Option<FoundBy>,
}

fn hub_type(kind: GuidKind) -> &'static str {
    match kind {
        GuidKind::Movie => "movie",
        GuidKind::Show => "show",
    }
}

fn search_types(kind: GuidKind) -> &'static str {
    match kind {
        GuidKind::Movie => "movies",
        GuidKind::Show => "tv",
    }
}

impl Client {
    pub fn find_title_copies(&self, query: &TitleQuery) -> Result<TitleCopies, GuidLookupError> {
        title_copies(query, |path| self.get_json(path))
    }

    pub fn catalogue_item(&self, rating_key: &str) -> Option<Metadata> {
        self.get_json(&catalogue_item_path(rating_key))?.metadata.into_iter().next()
    }
}

fn title_copies(
    query: &TitleQuery,
    mut fetch: impl FnMut(&str) -> Option<MediaContainer>,
) -> Result<TitleCopies, GuidLookupError> {
    let (found, route) = match query {
        TitleQuery::Movie(movie) => titled(GuidKind::Movie, movie, &mut fetch)?,
        TitleQuery::Episode { show, season, episode, ids } => {
            let (shows, route) = titled(GuidKind::Show, show, &mut fetch)?;
            let mut episodes = Vec::new();
            for show in shows {
                let rows = answer(&mut fetch, &episode_path(&show.rating_key, *season, *episode))?.metadata;
                episodes.extend(rows.into_iter().filter(|row| is_episode(row, *season, *episode)));
            }
            episodes.retain(|row| !CatalogIds::of(row).contradicts(ids));
            (episodes, route)
        }
    };
    let rows: Vec<Metadata> = found.into_iter().map(|row| with_versions(row, &mut fetch)).collect();
    Ok(TitleCopies { route: route.filter(|_| !rows.is_empty()), rows })
}

fn answer(
    fetch: &mut impl FnMut(&str) -> Option<MediaContainer>,
    path: &str,
) -> Result<MediaContainer, GuidLookupError> {
    fetch(path).ok_or(GuidLookupError::Unanswered)
}

fn titled(
    kind: GuidKind,
    wanted: &TitleIdentity,
    fetch: &mut impl FnMut(&str) -> Option<MediaContainer>,
) -> Result<(Vec<Metadata>, Option<FoundBy>), GuidLookupError> {
    let title = wanted.title.trim();
    let mut searched = None;
    if wanted.ids.has_catalogue_id() || wanted.ids.plex.is_some() {
        let guids: Vec<String> = wanted.ids.plex.iter().cloned().chain(wanted.ids.legacy_prefixes()).collect();
        let mut rows = answer(fetch, &guid_copies_path(kind, &guids))?.metadata;
        let mut hits = Vec::new();
        if wanted.ids.has_catalogue_id() && !title.is_empty() {
            hits = search(kind, title, fetch)?;
        }
        rows.extend(hits.extract_if(.., |hit| verified(hit, &wanted.ids)));
        rows.retain(|row| verified(row, &wanted.ids));
        rows.sort_by_key(|row| !is_exact(row, &wanted.ids));
        let mut keys: Vec<String> = Vec::new();
        rows.retain(|row| {
            let first = !keys.contains(&row.rating_key);
            if first {
                keys.push(row.rating_key.clone());
            }
            first
        });
        if !rows.is_empty() {
            return Ok((rows, Some(FoundBy::Id)));
        }
        if wanted.ids.has_catalogue_id() && !title.is_empty() {
            searched = Some(hits);
        }
    }
    if title.is_empty() {
        return Ok((Vec::new(), None));
    }
    let hits = match searched {
        Some(hits) => hits,
        None => search(kind, title, fetch)?,
    };
    let folded = fold_title(title);
    let same =
        hits.into_iter().filter(|hit| fold_title(&hit.title) == folded && years_agree(wanted.year, year_of(hit)));
    if !wanted.ids.has_catalogue_id() {
        return Ok((same.collect(), Some(FoundBy::Title)));
    }
    let kept = same.take(TITLE_FALLBACK_CHECKS).filter(|hit| !CatalogIds::of(hit).contradicts(&wanted.ids)).collect();
    Ok((kept, Some(FoundBy::Title)))
}

fn is_exact(row: &Metadata, wanted: &CatalogIds) -> bool {
    wanted.plex.as_deref().is_some_and(|plex| row.guid == plex)
}

fn verified(row: &Metadata, wanted: &CatalogIds) -> bool {
    is_exact(row, wanted) || CatalogIds::of(row).shares_an_id(wanted)
}

fn search(
    kind: GuidKind,
    title: &str,
    fetch: &mut impl FnMut(&str) -> Option<MediaContainer>,
) -> Result<Vec<Metadata>, GuidLookupError> {
    let container = answer(fetch, &title_search_path(kind, title))?;
    Ok(container.hub.into_iter().filter(|hub| hub.kind == hub_type(kind)).flat_map(|hub| hub.metadata).collect())
}

fn with_versions(row: Metadata, fetch: &mut impl FnMut(&str) -> Option<MediaContainer>) -> Metadata {
    if !row.media.is_empty() {
        return row;
    }
    fetch(&metadata_path(&row.rating_key, true)).and_then(|container| container.metadata.into_iter().next()).unwrap_or(row)
}

fn is_episode(row: &Metadata, season: i64, episode: i64) -> bool {
    row.kind == "episode" && row.index == episode && row.parent_index.unwrap_or(season) == season
}

fn year_of(row: &Metadata) -> Option<i64> {
    (row.year > 0).then_some(row.year)
}

fn years_agree(wanted: Option<i64>, found: Option<i64>) -> bool {
    match (wanted, found) {
        (Some(wanted), Some(found)) => (wanted - found).abs() <= 1,
        _ => true,
    }
}

fn fold_title(title: &str) -> String {
    title.chars().flat_map(char::to_lowercase).filter(|c| c.is_alphanumeric()).collect()
}

fn guid_copies_path(kind: GuidKind, guids: &[String]) -> String {
    format!("{}&includeGuids=1", guid_filter_path(kind, guids))
}

fn title_search_path(kind: GuidKind, title: &str) -> String {
    QueryBuilder::new("/hubs/search")
        .str("query", title)
        .str("searchTypes", search_types(kind))
        .int("includeGuids", 1)
        .int("limit", TITLE_SEARCH_LIMIT)
        .build()
}

fn catalogue_item_path(rating_key: &str) -> String {
    QueryBuilder::new(format!("/library/metadata/{rating_key}")).int("includeGuids", 1).int("skipRefresh", 1).build()
}

fn episode_path(show_rating_key: &str, season: i64, episode: i64) -> String {
    QueryBuilder::new("/library/all")
        .int("type", 4)
        .str("show.id", show_rating_key)
        .int("season.index", season)
        .int("episode.index", episode)
        .int("includeGuids", 1)
        .build()
}

#[cfg(test)]
#[path = "title_copies_tests.rs"]
mod tests;
