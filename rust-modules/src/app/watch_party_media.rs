use plx_owp::json::{Json, Text};
use plx_owp::matching::Candidate;
use plx_owp::party::HostError;
use plx_plex::plex::{
    CatalogIds, ClientKeys, FoundBy, GuidLookupError, KeyedClients, Media, Metadata, TitleCopies, TitleIdentity,
    TitleQuery,
};

pub(crate) const PLEZY_EXT: &str = "app.plezy";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Via {
    Plezy,
    Guid,
    Title,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Resolution {
    pub answer: Result<Vec<Candidate>, HostError>,
    pub via: Option<Via>,
    pub unanswered: usize,
    pub parts: Vec<(String, Vec<i64>)>,
}

impl Resolution {
    pub(crate) fn failed(reason: &str) -> Resolution {
        Resolution { answer: Err(HostError::new(reason)), via: None, unanswered: 0, parts: Vec::new() }
    }
}

pub(crate) trait Library {
    fn servers(&self) -> Vec<String>;
    fn item(&self, machine: &str, rating_key: &str) -> Option<Metadata>;
    fn copies(&self, machine: &str, query: &TitleQuery) -> Result<TitleCopies, GuidLookupError>;
}

pub(crate) struct Servers {
    keys: ClientKeys,
}

impl Servers {
    pub(crate) fn now() -> Servers {
        let mut keys = ClientKeys::default();
        super::adapters::stores::refill_client_keys(&mut keys);
        Servers { keys }
    }

    fn client(&self, machine: &str) -> Option<&'static plx_plex::plex::Client> {
        let sid = self.keys.sid_of_machine(machine)?;
        KeyedClients::new(&self.keys, plx_plex::plex::client_for).client(sid)
    }
}

impl Library for Servers {
    fn servers(&self) -> Vec<String> {
        self.keys.slots().filter_map(|sid| self.keys.machine_of(sid).map(str::to_owned)).collect()
    }

    fn item(&self, machine: &str, rating_key: &str) -> Option<Metadata> {
        self.client(machine)?.catalogue_item(rating_key)
    }

    fn copies(&self, machine: &str, query: &TitleQuery) -> Result<TitleCopies, GuidLookupError> {
        self.client(machine).ok_or(GuidLookupError::Unanswered)?.find_title_copies(query)
    }
}

pub(crate) struct Shortcut {
    pub server: String,
    pub item: String,
    pub version: Option<String>,
}

pub(crate) fn shortcut(media: &Json) -> Option<Shortcut> {
    let member = media.get("ext")?.get(PLEZY_EXT)?;
    let text = |name: &str| member.get(name).and_then(Json::as_text).map(|text| text.value.clone());
    let server = text("server").filter(|server| !server.is_empty() && server.len() <= 64)?;
    let item = text("item").filter(|item| is_key(item))?;
    let version = text("version").filter(|version| !version.is_empty());
    if version.as_deref().is_some_and(|version| !is_key(version)) {
        return None;
    }
    Some(Shortcut { server, item, version })
}

fn is_key(value: &str) -> bool {
    !value.is_empty() && value.len() <= 20 && value.bytes().all(|byte| byte.is_ascii_digit())
}

pub(crate) fn query_of(media: &Json) -> Option<TitleQuery> {
    let ids = ids_from(media.get("ids"));
    match media.get("kind")?.as_text()?.value.as_str() {
        "movie" => Some(TitleQuery::Movie(TitleIdentity { title: text_of(media.get("title")), year: int_of(media.get("year")), ids })),
        "episode" => {
            let series = media.get("series")?;
            let show = TitleIdentity {
                title: text_of(series.get("title")),
                year: int_of(series.get("year")),
                ids: ids_from(series.get("ids")),
            };
            Some(TitleQuery::Episode { show, season: int_of(media.get("season"))?, episode: int_of(media.get("episode"))?, ids })
        }
        _ => None,
    }
}

fn ids_from(ids: Option<&Json>) -> CatalogIds {
    let id = |namespace: &str| ids.and_then(|ids| ids.get(namespace)).and_then(Json::as_text).map(|text| text.value.as_str());
    CatalogIds::from_untrusted(id("plex"), id("imdb"), id("tmdb"), id("tvdb"))
}

fn text_of(value: Option<&Json>) -> String {
    value.and_then(Json::as_text).map(|text| text.value.clone()).unwrap_or_default()
}

fn int_of(value: Option<&Json>) -> Option<i64> {
    value.and_then(Json::as_int)
}

fn kind_matches(media: &Json, item: &Metadata) -> bool {
    match media.get("kind").and_then(Json::as_text).map(|text| text.value.as_str()) {
        Some("movie") => item.kind == "movie",
        Some("episode") => item.kind == "episode",
        Some("video") => plx_data::metadata::has_runtime(&item.kind),
        _ => false,
    }
}

pub(crate) fn candidates(machine: &str, item: &Metadata, first: Option<&str>) -> Vec<Candidate> {
    let mut versions: Vec<&Media> = item.media.iter().filter(|version| !version.part.is_empty()).collect();
    if let Some(at) = first.and_then(|first| versions.iter().position(|version| version.id.0.to_string() == first)) {
        let shared = versions.remove(at);
        versions.insert(0, shared);
    }
    versions
        .into_iter()
        .map(|version| {
            let reference = reference_of(machine, item, version);
            let duration_ms = version_duration(item, version);
            Candidate {
                id: reference.clone(),
                reference,
                duration_ms,
                size_bytes: version.part.iter().map(|part| (part.size > 0).then_some(part.size)).sum(),
                oshash: None,
                name: single_part_name(version),
                probe: duration_ms.is_none(),
            }
        })
        .collect()
}

pub(crate) fn version_parts(machine: &str, item: &Metadata) -> Vec<(String, Vec<i64>)> {
    item.media
        .iter()
        .filter(|version| !version.part.is_empty())
        .map(|version| (reference_of(machine, item, version), version.part.iter().map(|part| part.id).collect()))
        .collect()
}

fn reference_of(machine: &str, item: &Metadata, version: &Media) -> String {
    format!("{machine}:{}:{}", item.rating_key, version.id.0)
}

fn version_duration(item: &Metadata, version: &Media) -> Option<i64> {
    let parts: Option<i64> = version.part.iter().map(|part| (part.duration > 0).then_some(part.duration)).sum();
    parts.filter(|ms| *ms > 0).or_else(|| (item.media.len() == 1 && item.duration > 0).then_some(item.duration))
}

fn single_part_name(version: &Media) -> Option<String> {
    let [part] = version.part.as_slice() else { return None };
    part.file.rsplit(['/', '\\']).next().filter(|name| !name.is_empty()).map(str::to_owned)
}

pub(crate) fn parse_reference(reference: &str) -> Option<(&str, &str, i64)> {
    let mut parts = reference.rsplitn(3, ':');
    let version = parts.next()?.parse().ok()?;
    let rating_key = parts.next().filter(|key| is_key(key))?;
    let machine = parts.next().filter(|machine| !machine.is_empty())?;
    Some((machine, rating_key, version))
}

pub(crate) fn resolve(media: &Json, library: &(impl Library + ?Sized)) -> Resolution {
    let servers = library.servers();
    let mut found: Vec<Candidate> = Vec::new();
    let mut parts = Vec::new();
    let mut via = None;
    let mut unanswered = 0;
    if let Some(shortcut) = shortcut(media).filter(|shortcut| servers.contains(&shortcut.server)) {
        if let Some(item) = library.item(&shortcut.server, &shortcut.item).filter(|item| kind_matches(media, item)) {
            found.extend(candidates(&shortcut.server, &item, shortcut.version.as_deref()));
            parts.extend(version_parts(&shortcut.server, &item));
        }
        if !found.is_empty() {
            via = Some(Via::Plezy);
        }
    }
    if let Some(query) = query_of(media) {
        for machine in &servers {
            let Ok(copies) = library.copies(machine, &query) else {
                unanswered += 1;
                continue;
            };
            for row in &copies.rows {
                for candidate in candidates(machine, row, None) {
                    if !found.iter().any(|known| known.reference == candidate.reference) {
                        found.push(candidate);
                    }
                }
                parts.extend(version_parts(machine, row));
            }
            via = via.or(copies.route.map(|route| match route {
                FoundBy::Id => Via::Guid,
                FoundBy::Title => Via::Title,
            }));
        }
    }
    let answer = if found.is_empty() && unanswered > 0 { Err(HostError::new("a server did not answer")) } else { Ok(found) };
    Resolution { answer, via, unanswered, parts }
}

pub(crate) fn probe(reference: &str, library: &(impl Library + ?Sized)) -> Option<i64> {
    let (machine, rating_key, version) = parse_reference(reference)?;
    let item = library.item(machine, rating_key)?;
    let media = item.media.iter().find(|media| media.id.0 == version)?;
    version_duration(&item, media)
}

pub(crate) fn describe_playing(
    machine: &str,
    rating_key: &str,
    part_id: i64,
    player_duration_ms: Option<i64>,
    library: &(impl Library + ?Sized),
) -> Option<(Json, String)> {
    let item = library.item(machine, rating_key)?;
    let show = (item.kind == "episode" && is_key(&item.grandparent_rating_key))
        .then(|| library.item(machine, &item.grandparent_rating_key))
        .flatten();
    let version = item.media.iter().find(|version| version.part.iter().any(|part| part.id == part_id));
    let media = describe(&item, show.as_ref(), version, player_duration_ms)?;
    let reference = format!("{machine}:{rating_key}:{}", version.map_or(0, |version| version.id.0));
    Some((media, reference))
}

pub(crate) fn describe(item: &Metadata, show: Option<&Metadata>, version: Option<&Media>, player_duration_ms: Option<i64>) -> Option<Json> {
    let kind = match item.kind.as_str() {
        "movie" => "movie",
        "episode" => "episode",
        _ => "video",
    };
    let mut members = vec![member("kind", text(kind)), member("title", text(&descriptor_text(&item.title)?))];
    if kind == "movie" && item.year > 0 {
        members.push(member("year", Json::Int(item.year)));
    }
    if let Some(ids) = ids_json(&CatalogIds::of(item)) {
        members.push(member("ids", ids));
    }
    if kind == "episode" {
        let series_title = show.and_then(|show| descriptor_text(&show.title)).or_else(|| descriptor_text(&item.grandparent_title));
        if let Some(series_title) = series_title {
            let mut series = vec![member("title", text(&series_title))];
            if let Some(show) = show {
                if show.year > 0 {
                    series.push(member("year", Json::Int(show.year)));
                }
                if let Some(ids) = ids_json(&CatalogIds::of(show)) {
                    series.push(member("ids", ids));
                }
            }
            members.push(member("series", Json::Object(series)));
        }
        if let Some(season) = item.parent_index.filter(|season| *season >= 0) {
            members.push(member("season", Json::Int(season)));
        }
        if item.index > 0 {
            members.push(member("episode", Json::Int(item.index)));
        }
    }
    let duration = version.and_then(|version| version_duration(item, version)).or(player_duration_ms).filter(|ms| *ms > 0);
    if let Some(ms) = duration {
        members.push(member("durationMs", Json::Int(ms)));
    }
    let hints = version.and_then(file_hints);
    let with_file = hints.map(|hints| {
        let mut full = members.clone();
        full.push(member("file", hints));
        Json::Object(full)
    });
    with_file
        .filter(|media| plx_owp::media::check(media, plx_owp::media::Direction::Send).is_ok())
        .or_else(|| Some(Json::Object(members)).filter(|media| plx_owp::media::check(media, plx_owp::media::Direction::Send).is_ok()))
}

fn file_hints(version: &Media) -> Option<Json> {
    let mut members = Vec::new();
    let size: Option<i64> = version.part.iter().map(|part| (part.size > 0).then_some(part.size)).sum();
    if let Some(size) = size.filter(|size| *size > 0) {
        members.push(member("sizeBytes", Json::Int(size)));
    }
    if let Some(name) = single_part_name(version).as_deref().and_then(descriptor_text) {
        members.push(member("name", text(&name)));
    }
    (!members.is_empty()).then_some(Json::Object(members))
}

fn ids_json(ids: &CatalogIds) -> Option<Json> {
    let members: Vec<(Text, Json)> = [("imdb", &ids.imdb), ("tmdb", &ids.tmdb), ("tvdb", &ids.tvdb), ("plex", &ids.plex)]
        .into_iter()
        .filter_map(|(namespace, id)| id.as_deref().map(|id| member(namespace, text(id))))
        .collect();
    (!members.is_empty()).then_some(Json::Object(members))
}

fn member(name: &str, value: Json) -> (Text, Json) {
    (Text::new(name), value)
}

fn text(value: &str) -> Json {
    Json::Str(Text::new(value))
}

pub(crate) fn descriptor_text(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut space = false;
    for c in raw.chars() {
        if matches!(c, '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ') {
            space = !out.is_empty();
            continue;
        }
        if plx_owp::text::forbidden(c) {
            continue;
        }
        if space {
            out.push(' ');
        }
        space = false;
        out.push(c);
    }
    (!out.is_empty()).then_some(out)
}

pub(crate) fn describe_line(describe: u64, described: bool) -> String {
    let outcome = if described { "built" } else { "refused" };
    format!("watchparty: describe #{describe}: descriptor {outcome}")
}

pub(crate) fn resolve_line(search: u64, resolution: &Resolution) -> String {
    let via = match resolution.via {
        Some(Via::Plezy) => " via app.plezy",
        Some(Via::Guid) => " via guid",
        Some(Via::Title) => " via title",
        None => "",
    };
    let silent = match resolution.unanswered {
        0 => String::new(),
        servers => format!(", {servers} server(s) did not answer"),
    };
    match &resolution.answer {
        Ok(found) => format!("watchparty: resolve #{search}: {} candidate(s){via}{silent}", found.len()),
        Err(_) => format!("watchparty: resolve #{search}: no answer{silent}"),
    }
}

pub(crate) fn probe_line(probe: u64, duration_ms: Option<i64>) -> String {
    let known = if duration_ms.is_some() { "known" } else { "unknown" };
    format!("watchparty: probe #{probe}: duration {known}")
}

#[cfg(test)]
#[path = "watch_party_media_tests.rs"]
mod tests;
