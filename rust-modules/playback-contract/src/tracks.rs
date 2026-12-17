//! Container track names shared without Plex metadata or native decoder dependencies.

/// **The names the CONTAINER gives its audio and subtitle tracks**, each list in file order.
///
/// Published once by the demuxer when it opens a part (`ff`), read by the in-player track
/// menu. Both `Vec`s are dense — a track the file does not name contributes an EMPTY string rather
/// than being skipped — because position is the whole join: the N-th entry is the N-th stream of
/// that type, which is the ordinal `metadata::sub_render_ordinal` resolves a menu row to. Skipping
/// unnamed tracks would silently shift every name after the first untagged one onto its neighbour,
/// which is worse than showing none: a wrong name is indistinguishable from a right one.
#[derive(Default, Clone)]
pub struct TrackNames {
    pub audio: Vec<String>,
    pub subs: Vec<String>,
}

impl TrackNames {
    /// `Default`, but callable from `Shared::new`, which is a `const fn`.
    pub const fn new() -> Self {
        Self {
            audio: Vec::new(),
            subs: Vec::new(),
        }
    }
    /// The name of the `i`-th subtitle stream in file order, or `""` — `i` is what
    /// `metadata::sub_render_ordinal` answers, and its `-1` (an external sidecar, which is not in
    /// the container at all) can be passed straight in.
    pub fn sub(&self, i: i32) -> &str {
        usize::try_from(i)
            .ok()
            .and_then(|i| self.subs.get(i))
            .map(String::as_str)
            .unwrap_or("")
    }
    /// The same for audio — `metadata::audio_ordinal`'s answer.
    pub fn audio(&self, i: i32) -> &str {
        usize::try_from(i)
            .ok()
            .and_then(|i| self.audio.get(i))
            .map(String::as_str)
            .unwrap_or("")
    }
}

/// ISO 639-1 / 639-2 bibliographic and terminology spellings from Debian iso-codes:
/// https://salsa.debian.org/iso-codes-team/iso-codes/-/raw/main/data/iso_639-2.json
/// (retrieved 2026-09-27). Plex preferences use 639-1; PMS commonly uses either 639-2 form.
pub const LANG_SPELLINGS: &[&[&str]] = &[
    &["aa", "aar"],
    &["ab", "abk"],
    &["af", "afr"],
    &["ak", "aka"],
    &["am", "amh"],
    &["ar", "ara"],
    &["an", "arg"],
    &["as", "asm"],
    &["av", "ava"],
    &["ae", "ave"],
    &["ay", "aym"],
    &["az", "aze"],
    &["ba", "bak"],
    &["bm", "bam"],
    &["be", "bel"],
    &["bn", "ben"],
    &["bi", "bis"],
    &["bo", "bod", "tib"],
    &["bs", "bos"],
    &["br", "bre"],
    &["bg", "bul"],
    &["ca", "cat"],
    &["cs", "ces", "cze"],
    &["ch", "cha"],
    &["ce", "che"],
    &["cu", "chu"],
    &["cv", "chv"],
    &["kw", "cor"],
    &["co", "cos"],
    &["cr", "cre"],
    &["cy", "cym", "wel"],
    &["da", "dan"],
    &["de", "deu", "ger"],
    &["dv", "div"],
    &["dz", "dzo"],
    &["el", "ell", "gre"],
    &["en", "eng"],
    &["eo", "epo"],
    &["et", "est"],
    &["eu", "eus", "baq"],
    &["ee", "ewe"],
    &["fo", "fao"],
    &["fa", "fas", "per"],
    &["fj", "fij"],
    &["fi", "fin"],
    &["fr", "fra", "fre"],
    &["fy", "fry"],
    &["ff", "ful"],
    &["gd", "gla"],
    &["ga", "gle"],
    &["gl", "glg"],
    &["gv", "glv"],
    &["gn", "grn"],
    &["gu", "guj"],
    &["ht", "hat"],
    &["ha", "hau"],
    &["he", "heb"],
    &["hz", "her"],
    &["hi", "hin"],
    &["ho", "hmo"],
    &["hr", "hrv", "scr"],
    &["hu", "hun"],
    &["hy", "hye", "arm"],
    &["ig", "ibo"],
    &["io", "ido"],
    &["ii", "iii"],
    &["iu", "iku"],
    &["ie", "ile"],
    &["ia", "ina"],
    &["id", "ind"],
    &["ik", "ipk"],
    &["is", "isl", "ice"],
    &["it", "ita"],
    &["jv", "jav"],
    &["ja", "jpn"],
    &["kl", "kal"],
    &["kn", "kan"],
    &["ks", "kas"],
    &["ka", "kat", "geo"],
    &["kr", "kau"],
    &["kk", "kaz"],
    &["km", "khm"],
    &["ki", "kik"],
    &["rw", "kin"],
    &["ky", "kir"],
    &["kv", "kom"],
    &["kg", "kon"],
    &["ko", "kor"],
    &["kj", "kua"],
    &["ku", "kur"],
    &["lo", "lao"],
    &["la", "lat"],
    &["lv", "lav"],
    &["li", "lim"],
    &["ln", "lin"],
    &["lt", "lit"],
    &["lb", "ltz"],
    &["lu", "lub"],
    &["lg", "lug"],
    &["mh", "mah"],
    &["ml", "mal"],
    &["mr", "mar"],
    &["mk", "mkd", "mac"],
    &["mg", "mlg"],
    &["mt", "mlt"],
    &["mn", "mon"],
    &["mi", "mri", "mao"],
    &["ms", "msa", "may"],
    &["my", "mya", "bur"],
    &["na", "nau"],
    &["nv", "nav"],
    &["nr", "nbl"],
    &["nd", "nde"],
    &["ng", "ndo"],
    &["ne", "nep"],
    &["nl", "nld", "dut"],
    &["nn", "nno"],
    &["nb", "nob"],
    &["no", "nor", "nb", "nob"],
    &["ny", "nya"],
    &["oc", "oci"],
    &["oj", "oji"],
    &["or", "ori"],
    &["om", "orm"],
    &["os", "oss"],
    &["pa", "pan"],
    &["pi", "pli"],
    &["pl", "pol"],
    &["pt", "por"],
    &["ps", "pus"],
    &["qu", "que"],
    &["rm", "roh"],
    &["ro", "ron", "rum"],
    &["rn", "run"],
    &["ru", "rus"],
    &["sg", "sag"],
    &["sa", "san"],
    &["si", "sin"],
    &["sk", "slk", "slo"],
    &["sl", "slv"],
    &["se", "sme"],
    &["sm", "smo"],
    &["sn", "sna"],
    &["sd", "snd"],
    &["so", "som"],
    &["st", "sot"],
    &["es", "spa"],
    &["sq", "sqi", "alb"],
    &["sc", "srd"],
    &["sr", "srp"],
    &["ss", "ssw"],
    &["su", "sun"],
    &["sw", "swa"],
    &["sv", "swe"],
    &["ty", "tah"],
    &["ta", "tam"],
    &["tt", "tat"],
    &["te", "tel"],
    &["tg", "tgk"],
    &["tl", "tgl"],
    &["th", "tha"],
    &["ti", "tir"],
    &["to", "ton"],
    &["tn", "tsn"],
    &["ts", "tso"],
    &["tk", "tuk"],
    &["tr", "tur"],
    &["tw", "twi"],
    &["ug", "uig"],
    &["uk", "ukr"],
    &["ur", "urd"],
    &["uz", "uzb"],
    &["ve", "ven"],
    &["vi", "vie"],
    &["vo", "vol"],
    &["wa", "wln"],
    &["wo", "wol"],
    &["xh", "xho"],
    &["yi", "yid"],
    &["yo", "yor"],
    &["za", "zha"],
    &["zh", "zho", "chi"],
    &["zu", "zul"],
];

/// The ISO 639-1 (TWO-letter) spelling of a tag's language, read from the same rows
/// [`lang_key`] folds by, or `None` when the language has no two-letter code.
///
/// **Not [`lang_key`].** That key is the LEXICOGRAPHICALLY smallest spelling of a row — Dutch's
/// `["nl", "nld", "dut"]` keys to `"dut"` — chosen so grouping is stable, never as a wire format.
/// The subtitle search needs this one: PMS answers a 3-letter `language` with an HTTP 500
/// (`docs/pms-api.md` §8), so the code it is sent must be the two-letter spelling.
pub fn two_letter_code(tag: &str) -> Option<String> {
    let primary = tag.trim().split(['-', '_']).next().unwrap_or("").to_ascii_lowercase();
    if primary.len() == 2 && primary.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Some(primary);
    }
    LANG_SPELLINGS
        .iter()
        .filter(|spellings| spellings.contains(&primary.as_str()))
        .flat_map(|spellings| spellings.iter().copied())
        .find(|spelling| spelling.len() == 2)
        .map(str::to_string)
}

/// **The one canonical spelling of a language tag's LANGUAGE**, the key [`lang_matches`] compares
/// by: the primary subtag, lower-cased, folded onto the first spelling of its [`LANG_SPELLINGS`]
/// row(s) when it has one (`"fr-CA"`, `"fre"` and `"fra"` all answer `"fr"`), or itself when it
/// has none. `None` for an empty tag, which names no language and so matches nothing. A caller that
/// groups many tracks computes this ONCE per track and buckets by it, rather than asking
/// `lang_matches` pairwise.
pub fn lang_key(tag: &str) -> Option<std::borrow::Cow<'static, str>> {
    let primary = tag.trim().split(['-', '_']).next().unwrap_or("").to_ascii_lowercase();
    if primary.is_empty() {
        return None;
    }
    // The smallest spelling over EVERY row that lists it, not the first row's head: Norwegian is
    // listed both as `nb`/`nob` and as `no`/`nor`/`nb`/`nob`, and all four must share one key.
    let canonical = LANG_SPELLINGS
        .iter()
        .filter(|spellings| spellings.contains(&primary.as_str()))
        .flat_map(|spellings| spellings.iter().copied())
        .min();
    Some(match canonical {
        Some(spelling) => std::borrow::Cow::Borrowed(spelling),
        None => std::borrow::Cow::Owned(primary),
    })
}

/// Do two language tags name the same language? Either side may be a Plex preference
/// (`"hu-HU"`, `"pt-BR"`) or a stream's ISO-639-2 `languageCode` (`"hun"`, `"ger"`/`"deu"`), so the
/// same test serves a preference against a stream AND a picked stream against its siblings (a
/// `fre` pick and a `fra` sibling are one language). Only the primary subtag counts — a stream
/// says "Portuguese", never "Brazilian". An empty tag matches nothing. Same [`lang_key`] = same
/// language.
pub fn lang_matches(a: &str, b: &str) -> bool {
    matches!((lang_key(a), lang_key(b)), (Some(a), Some(b)) if a == b)
}

#[cfg(test)]
mod lang_matches_tests {
    use super::{lang_key, lang_matches, two_letter_code, LANG_SPELLINGS};

    #[test]
    fn a_regional_bcp47_tag_matches_the_iso_639_2_bibliographic_and_terminology_forms() {
        assert!(lang_matches("fr-CA", "fra"));
        assert!(lang_matches("fr-CA", "fre"));
        assert!(!lang_matches("fr-CA", "eng"));
    }

    #[test]
    fn lang_key_agrees_with_the_pairwise_row_rule() {
        for row in LANG_SPELLINGS {
            for a in row.iter() {
                for b in row.iter() {
                    assert!(lang_matches(a, b), "{a} vs {b}");
                }
            }
        }
        for r1 in LANG_SPELLINGS {
            for r2 in LANG_SPELLINGS {
                if !r1.iter().any(|a| r2.contains(a)) {
                    assert!(!lang_matches(r1[0], r2[0]), "{} vs {}", r1[0], r2[0]);
                }
            }
        }
        assert_eq!(lang_key("fre").as_deref(), Some("fr"));
        assert_eq!(lang_key("xx-YY").as_deref(), Some("xx"));
        assert_eq!(lang_key("  "), None);
    }

    #[test]
    fn two_letter_code_resolves_iso_639_2_and_bcp47_tags() {
        assert_eq!(two_letter_code("dut").as_deref(), Some("nl"));
        assert_eq!(two_letter_code("nld").as_deref(), Some("nl"));
        assert_eq!(two_letter_code("fr-CA").as_deref(), Some("fr"));
        assert_eq!(two_letter_code("ger").as_deref(), Some("de"));
        assert_eq!(two_letter_code("und"), None);
        assert_eq!(two_letter_code(""), None);
    }
}
