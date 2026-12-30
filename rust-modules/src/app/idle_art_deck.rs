//! Sans-IO state machine for full-library screensaver page probing, O(sections)-memory shuffled
//! lap traversal, unshown-slide preservation across wakes, missed-section recovery, and retry
//! backoff. Driven by `app/idle_art.rs`, which executes `DeckEffect`s on background workers and
//! returns results as addressed `DeckEvent`s.
#![deny(clippy::wildcard_enum_match_arm)]

use plx_data::pms::PmsMovie;
use plx_plex::plex::ServerId;
use std::collections::{HashSet, VecDeque};

/// Items fetched per PMS section page while cycling across the full library.
pub(crate) const LIBRARY_PAGE_SIZE: i64 = 24;
/// How many pages one background fetch may probe before returning if an earlier page holds no art.
pub(crate) const PAGES_PER_FETCH: usize = 4;
/// Cooldown before retrying after a failed or empty library fetch (avoids spinning when offline).
pub(crate) const RETRY_BACKOFF_MS: u32 = 15_000;
/// Upper bound on total virtual pages representable in the 60-bit Feistel domain (far above any
/// real Plex library; prevents overflow when summing untrusted server counts).
const FEISTEL_DOMAIN_LIMIT: u64 = 1u64 << 60;

pub(crate) type SectionTarget = (ServerId, i64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PageCoord {
    pub sid: ServerId,
    pub section_key: i64,
    pub start: i64,
}

/// Compact O(1)-memory descriptor for one probed library section's contiguous page range.
/// Storing spans instead of materializing one `PageCoord` per 24 items keeps probe memory O(sections)
/// regardless of server-reported `totalSize`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SectionSpan {
    pub sid: ServerId,
    pub section_key: i64,
    pub page_offset: u64,
    pub page_count: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DeckScope {
    pub profile_scope: u32,
    pub roster_gen: u32,
    pub targets: Vec<SectionTarget>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum LapCoverage {
    Complete,
    Partial {
        missed: Vec<SectionTarget>,
        retry_at: u32,
    },
}

#[derive(Clone, PartialEq)]
struct LapState {
    spans: Vec<SectionSpan>,
    total_pages: u64,
    lap_seed: u64,
    cursor: u64,
    seen: HashSet<(u16, String)>,
    buffered: VecDeque<PmsMovie>,
    coverage: LapCoverage,
}

#[derive(Clone, PartialEq)]
enum DeckPhase {
    Unprobed,
    UnprobedBackoff {
        retry_at: u32,
        buffered: VecDeque<PmsMovie>,
    },
    Probing {
        buffered: VecDeque<PmsMovie>,
    },
    Ready {
        lap: LapState,
    },
    ReadyBackoff {
        lap: LapState,
        retry_at: u32,
    },
    FetchingPage {
        lap: LapState,
        prev_cursor: u64,
    },
}

#[derive(Clone, PartialEq)]
pub(crate) enum DeckEvent {
    SyncScope {
        scope: DeckScope,
    },
    ReturnUnshown {
        items: Vec<PmsMovie>,
    },
    RequestFetch {
        now: u32,
        seed: u64,
    },
    SpawnFailed {
        generation: u64,
        now: u32,
    },
    ProbeCompleted {
        generation: u64,
        now: u32,
        spans: Vec<SectionSpan>,
        total_pages: u64,
        lap_seed: u64,
        cursor: u64,
        missed: Vec<SectionTarget>,
        items: Vec<PmsMovie>,
    },
    PageCompleted {
        generation: u64,
        now: u32,
        consumed: u64,
        recovered_counts: Vec<(ServerId, i64, i64)>,
        still_missed: Vec<SectionTarget>,
        items: Vec<PmsMovie>,
    },
}

#[derive(Clone, PartialEq)]
pub(crate) enum DeckEffect {
    ScopeReset,
    SpawnProbe {
        generation: u64,
        seed: u64,
        targets: Vec<SectionTarget>,
    },
    SpawnPage {
        generation: u64,
        seed: u64,
        candidates: Vec<PageCoord>,
        retry_missed: Vec<SectionTarget>,
    },
    DeliverItems(Vec<PmsMovie>),
}

/// Persistent full-library page deck kept across wake/idle cycles within one profile session so
/// the screensaver walks every movie and TV show without restarting from the same items.
#[derive(Clone, PartialEq)]
pub(crate) struct LibraryDeck {
    state: DeckPhase,
    scope: DeckScope,
    generation: u64,
}

impl LibraryDeck {
    pub(crate) fn new() -> LibraryDeck {
        LibraryDeck {
            state: DeckPhase::Unprobed,
            scope: DeckScope {
                profile_scope: 0,
                roster_gen: 0,
                targets: Vec::new(),
            },
            generation: 0,
        }
    }

    pub(crate) fn step(&mut self, event: DeckEvent, effects: &mut Vec<DeckEffect>) {
        self.transition(event, effects);
    }

    fn transition(&mut self, event: DeckEvent, effects: &mut Vec<DeckEffect>) {
        match event {
            DeckEvent::SyncScope { scope } => {
                if self.scope == scope {
                    return;
                }
                self.state = DeckPhase::Unprobed;
                self.scope = scope;
                self.generation = self.generation.wrapping_add(1);
                effects.push(DeckEffect::ScopeReset);
            }
            DeckEvent::ReturnUnshown { items } => {
                if items.is_empty() {
                    return;
                }
                let prev = std::mem::replace(&mut self.state, DeckPhase::Unprobed);
                self.state = match prev {
                    DeckPhase::Ready { mut lap } => {
                        prepend_unshown(&mut lap.buffered, items);
                        DeckPhase::Ready { lap }
                    }
                    DeckPhase::ReadyBackoff { mut lap, retry_at } => {
                        prepend_unshown(&mut lap.buffered, items);
                        DeckPhase::ReadyBackoff { lap, retry_at }
                    }
                    DeckPhase::FetchingPage {
                        mut lap,
                        prev_cursor,
                    } => {
                        prepend_unshown(&mut lap.buffered, items);
                        DeckPhase::FetchingPage { lap, prev_cursor }
                    }
                    DeckPhase::Probing { mut buffered } => {
                        prepend_unshown(&mut buffered, items);
                        DeckPhase::Probing { buffered }
                    }
                    DeckPhase::UnprobedBackoff {
                        retry_at,
                        mut buffered,
                    } => {
                        prepend_unshown(&mut buffered, items);
                        DeckPhase::UnprobedBackoff { retry_at, buffered }
                    }
                    DeckPhase::Unprobed => DeckPhase::Unprobed,
                };
            }
            DeckEvent::RequestFetch { now, seed } => {
                if self.scope.targets.is_empty() {
                    return;
                }
                let prev = std::mem::replace(&mut self.state, DeckPhase::Unprobed);
                match prev {
                    DeckPhase::Unprobed => {
                        self.state = DeckPhase::Probing {
                            buffered: VecDeque::new(),
                        };
                        effects.push(DeckEffect::SpawnProbe {
                            generation: self.generation,
                            seed,
                            targets: self.scope.targets.clone(),
                        });
                    }
                    DeckPhase::UnprobedBackoff {
                        retry_at,
                        mut buffered,
                    } => {
                        if !buffered.is_empty() {
                            effects.push(DeckEffect::DeliverItems(buffered.drain(..).collect()));
                            self.state = DeckPhase::UnprobedBackoff { retry_at, buffered };
                        } else if backoff_active(retry_at, now) {
                            self.state = DeckPhase::UnprobedBackoff { retry_at, buffered };
                        } else {
                            self.state = DeckPhase::Probing { buffered };
                            effects.push(DeckEffect::SpawnProbe {
                                generation: self.generation,
                                seed,
                                targets: self.scope.targets.clone(),
                            });
                        }
                    }
                    DeckPhase::Probing { mut buffered } => {
                        if !buffered.is_empty() {
                            effects.push(DeckEffect::DeliverItems(buffered.drain(..).collect()));
                        }
                        self.state = DeckPhase::Probing { buffered };
                    }
                    DeckPhase::FetchingPage {
                        mut lap,
                        prev_cursor,
                    } => {
                        if !lap.buffered.is_empty() {
                            effects.push(DeckEffect::DeliverItems(lap.buffered.drain(..).collect()));
                        }
                        self.state = DeckPhase::FetchingPage { lap, prev_cursor };
                    }
                    DeckPhase::ReadyBackoff { mut lap, retry_at } => {
                        if !lap.buffered.is_empty() {
                            effects.push(DeckEffect::DeliverItems(lap.buffered.drain(..).collect()));
                            self.state = DeckPhase::ReadyBackoff { lap, retry_at };
                        } else if backoff_active(retry_at, now) {
                            self.state = DeckPhase::ReadyBackoff { lap, retry_at };
                        } else {
                            let (next, maybe_fx) = dispatch_next_page(
                                lap,
                                self.generation,
                                now,
                                seed,
                                &self.scope.targets,
                            );
                            self.state = next;
                            if let Some(fx) = maybe_fx {
                                effects.push(fx);
                            }
                        }
                    }
                    DeckPhase::Ready { mut lap } => {
                        if !lap.buffered.is_empty() {
                            effects.push(DeckEffect::DeliverItems(lap.buffered.drain(..).collect()));
                            self.state = DeckPhase::Ready { lap };
                        } else {
                            let (next, maybe_fx) = dispatch_next_page(
                                lap,
                                self.generation,
                                now,
                                seed,
                                &self.scope.targets,
                            );
                            self.state = next;
                            if let Some(fx) = maybe_fx {
                                effects.push(fx);
                            }
                        }
                    }
                }
            }
            DeckEvent::SpawnFailed { generation, now } => {
                if generation != self.generation {
                    return;
                }
                let prev = std::mem::replace(&mut self.state, DeckPhase::Unprobed);
                let retry_at = now.wrapping_add(RETRY_BACKOFF_MS);
                self.state = match prev {
                    DeckPhase::Probing { buffered } => {
                        DeckPhase::UnprobedBackoff { retry_at, buffered }
                    }
                    DeckPhase::FetchingPage {
                        mut lap,
                        prev_cursor,
                    } => {
                        lap.cursor = prev_cursor;
                        DeckPhase::ReadyBackoff { lap, retry_at }
                    }
                    DeckPhase::Unprobed => DeckPhase::Unprobed,
                    DeckPhase::UnprobedBackoff {
                        retry_at: existing,
                        buffered,
                    } => DeckPhase::UnprobedBackoff {
                        retry_at: existing,
                        buffered,
                    },
                    DeckPhase::Ready { lap } => DeckPhase::Ready { lap },
                    DeckPhase::ReadyBackoff {
                        lap,
                        retry_at: existing,
                    } => DeckPhase::ReadyBackoff {
                        lap,
                        retry_at: existing,
                    },
                };
            }
            DeckEvent::ProbeCompleted {
                generation,
                now,
                spans,
                total_pages,
                lap_seed,
                cursor,
                missed,
                items,
            } => {
                if generation != self.generation {
                    return;
                }
                let prev = std::mem::replace(&mut self.state, DeckPhase::Unprobed);
                self.state = match prev {
                    DeckPhase::Probing { mut buffered } => {
                        if total_pages == 0 || spans.is_empty() {
                            DeckPhase::UnprobedBackoff {
                                retry_at: now.wrapping_add(RETRY_BACKOFF_MS),
                                buffered,
                            }
                        } else {
                            let mut seen = HashSet::new();
                            let mut delivered: Vec<PmsMovie> = buffered.drain(..).collect();
                            for item in &delivered {
                                if !item.rk.is_empty() {
                                    seen.insert((item.sid.raw(), item.rk.clone()));
                                }
                            }
                            let fresh = dedup_lap_items(&mut seen, items);
                            delivered.extend(fresh);
                            let coverage = if missed.is_empty() {
                                LapCoverage::Complete
                            } else {
                                LapCoverage::Partial {
                                    missed,
                                    retry_at: now.wrapping_add(RETRY_BACKOFF_MS),
                                }
                            };
                            let lap_done = cursor >= total_pages;
                            let lap = LapState {
                                spans,
                                total_pages,
                                lap_seed,
                                cursor: cursor.min(total_pages),
                                seen,
                                buffered: VecDeque::new(),
                                coverage,
                            };
                            let empty = delivered.is_empty();
                            if !empty {
                                effects.push(DeckEffect::DeliverItems(delivered));
                            }
                            if empty || lap_done {
                                // Pace lap-boundary re-probes (including 1-title/1-page libraries)
                                // so completed laps never spin back-to-back network workers.
                                DeckPhase::ReadyBackoff {
                                    lap,
                                    retry_at: now.wrapping_add(RETRY_BACKOFF_MS),
                                }
                            } else {
                                DeckPhase::Ready { lap }
                            }
                        }
                    }
                    DeckPhase::Unprobed => DeckPhase::Unprobed,
                    DeckPhase::UnprobedBackoff { retry_at, buffered } => {
                        DeckPhase::UnprobedBackoff { retry_at, buffered }
                    }
                    DeckPhase::Ready { lap } => DeckPhase::Ready { lap },
                    DeckPhase::ReadyBackoff { lap, retry_at } => {
                        DeckPhase::ReadyBackoff { lap, retry_at }
                    }
                    DeckPhase::FetchingPage { lap, prev_cursor } => {
                        DeckPhase::FetchingPage { lap, prev_cursor }
                    }
                };
            }
            DeckEvent::PageCompleted {
                generation,
                now,
                consumed,
                recovered_counts,
                still_missed,
                items,
            } => {
                if generation != self.generation {
                    return;
                }
                let prev = std::mem::replace(&mut self.state, DeckPhase::Unprobed);
                self.state = match prev {
                    DeckPhase::FetchingPage {
                        mut lap,
                        prev_cursor,
                    } => {
                        lap.cursor = prev_cursor.saturating_add(consumed).min(lap.total_pages);
                        if !recovered_counts.is_empty() {
                            merge_recovered_sections(&mut lap, &recovered_counts, now);
                        }
                        if !still_missed.is_empty() {
                            lap.coverage = LapCoverage::Partial {
                                missed: still_missed,
                                retry_at: now.wrapping_add(RETRY_BACKOFF_MS),
                            };
                        } else if matches!(lap.coverage, LapCoverage::Partial { .. })
                            && !recovered_counts.is_empty()
                        {
                            lap.coverage = LapCoverage::Complete;
                        }
                        let fresh = dedup_lap_items(&mut lap.seen, items);
                        let empty = fresh.is_empty();
                        if !empty {
                            effects.push(DeckEffect::DeliverItems(fresh));
                        }
                        if empty || lap.cursor >= lap.total_pages {
                            DeckPhase::ReadyBackoff {
                                lap,
                                retry_at: now.wrapping_add(RETRY_BACKOFF_MS),
                            }
                        } else {
                            DeckPhase::Ready { lap }
                        }
                    }
                    DeckPhase::Unprobed => DeckPhase::Unprobed,
                    DeckPhase::UnprobedBackoff { retry_at, buffered } => {
                        DeckPhase::UnprobedBackoff { retry_at, buffered }
                    }
                    DeckPhase::Probing { buffered } => DeckPhase::Probing { buffered },
                    DeckPhase::Ready { lap } => DeckPhase::Ready { lap },
                    DeckPhase::ReadyBackoff { lap, retry_at } => {
                        DeckPhase::ReadyBackoff { lap, retry_at }
                    }
                };
            }
        }
    }
}

impl Default for LibraryDeck {
    fn default() -> LibraryDeck {
        LibraryDeck::new()
    }
}

fn prepend_unshown(buffered: &mut VecDeque<PmsMovie>, items: Vec<PmsMovie>) {
    for item in items.into_iter().rev() {
        buffered.push_front(item);
    }
}

fn merge_recovered_sections(
    lap: &mut LapState,
    recovered_counts: &[(ServerId, i64, i64)],
    now: u32,
) {
    let mut combined: Vec<(ServerId, i64, i64)> = lap
        .spans
        .iter()
        .map(|s| {
            let approx_items = s
                .page_count
                .saturating_mul(LIBRARY_PAGE_SIZE as u64)
                .min(i64::MAX as u64) as i64;
            (s.sid, s.section_key, approx_items)
        })
        .collect();
    for &(sid, key, total) in recovered_counts {
        if total <= 0 {
            continue;
        }
        if !combined
            .iter()
            .any(|&(s, k, _)| s == sid && k == key)
        {
            combined.push((sid, key, total));
        }
    }
    let (spans, total_pages) = build_page_spans(&combined);
    if total_pages > 0 {
        lap.spans = spans;
        lap.total_pages = total_pages;
        // Start a fresh permutation over the expanded span set while preserving `lap.seen` so
        // already-shown titles do not repeat in this lap.
        lap.cursor = 0;
        lap.lap_seed = splitmix64(lap.lap_seed ^ (now as u64));
    }
}

fn backoff_active(retry_at: u32, now: u32) -> bool {
    (retry_at.wrapping_sub(now) as i32) > 0
}

fn dedup_lap_items(seen: &mut HashSet<(u16, String)>, items: Vec<PmsMovie>) -> Vec<PmsMovie> {
    let mut out = Vec::with_capacity(items.len());
    for m in items {
        if m.art.is_empty() || m.rk.is_empty() {
            continue;
        }
        if seen.insert((m.sid.raw(), m.rk.clone())) {
            out.push(m);
        }
    }
    out
}

fn dispatch_next_page(
    mut lap: LapState,
    generation: u64,
    now: u32,
    seed: u64,
    targets: &[SectionTarget],
) -> (DeckPhase, Option<DeckEffect>) {
    if lap.total_pages == 0 || lap.cursor >= lap.total_pages {
        // Completed a full lap across every library page: re-probe all section counts so newly
        // added titles and previously unavailable sections enter the next lap.
        return (
            DeckPhase::Probing {
                buffered: lap.buffered,
            },
            Some(DeckEffect::SpawnProbe {
                generation,
                seed,
                targets: targets.to_vec(),
            }),
        );
    }
    let prev_cursor = lap.cursor;
    let mut candidates = Vec::with_capacity(PAGES_PER_FETCH);
    while candidates.len() < PAGES_PER_FETCH && lap.cursor < lap.total_pages {
        let perm = feistel_permute(lap.cursor, lap.total_pages, lap.lap_seed);
        lap.cursor = lap.cursor.saturating_add(1);
        if let Some(coord) = page_coord_at(&lap.spans, perm) {
            candidates.push(coord);
        }
    }
    if candidates.is_empty() {
        return (
            DeckPhase::Probing {
                buffered: lap.buffered,
            },
            Some(DeckEffect::SpawnProbe {
                generation,
                seed,
                targets: targets.to_vec(),
            }),
        );
    }
    let retry_missed = match &lap.coverage {
        LapCoverage::Complete => Vec::new(),
        LapCoverage::Partial { missed, retry_at } => {
            if backoff_active(*retry_at, now) {
                Vec::new()
            } else {
                missed.clone()
            }
        }
    };
    (
        DeckPhase::FetchingPage { lap, prev_cursor },
        Some(DeckEffect::SpawnPage {
            generation,
            seed,
            candidates,
            retry_missed,
        }),
    )
}

pub(crate) fn splitmix64(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

pub(crate) fn shuffle_with_seed<T>(items: &mut [T], seed: u64) {
    let mut state = seed ^ 0x9E37_79B9_7F4A_7C15;
    if state == 0 {
        state = 0xD1B5_4A32_D192_ED03;
    }
    for i in (1..items.len()).rev() {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let j = (splitmix64(state) as usize) % (i + 1);
        items.swap(i, j);
    }
}

/// 4-round cycle-walking Feistel bijection over `0..n` using O(1) memory.
/// Every cursor `0..n` maps to a unique index in `0..n` for a fixed `seed`.
pub(crate) fn feistel_permute(x: u64, n: u64, seed: u64) -> u64 {
    if n <= 1 {
        return 0;
    }
    let bits = (64 - (n - 1).leading_zeros()).max(2);
    let half = bits.div_ceil(2);
    let mask = (1u64 << half) - 1;
    let mut v = x % n;
    loop {
        let mut l = (v >> half) & mask;
        let mut r = v & mask;
        for round in 0..4u64 {
            let f = splitmix64(r ^ seed ^ round.wrapping_mul(0x9E37_79B9_7F4A_7C15)) & mask;
            let next_l = r;
            let next_r = l ^ f;
            l = next_l;
            r = next_r;
        }
        v = (l << half) | r;
        if v < n {
            return v;
        }
    }
}

/// Build compact per-section page spans in O(sections) time and memory regardless of `total`.
pub(crate) fn build_page_spans(counts: &[(ServerId, i64, i64)]) -> (Vec<SectionSpan>, u64) {
    let mut spans = Vec::with_capacity(counts.len());
    let mut total_pages: u64 = 0;
    let page_size = LIBRARY_PAGE_SIZE as u64;
    for &(sid, section_key, total) in counts {
        if total <= 0 {
            continue;
        }
        let page_count = (total as u64).div_ceil(page_size);
        let Some(next_total) = total_pages.checked_add(page_count) else {
            continue;
        };
        if next_total > FEISTEL_DOMAIN_LIMIT {
            continue;
        }
        spans.push(SectionSpan {
            sid,
            section_key,
            page_offset: total_pages,
            page_count,
        });
        total_pages = next_total;
    }
    (spans, total_pages)
}

/// Resolve a virtual page index `idx < total_pages` into its concrete PMS `(sid, section_key, start)`.
pub(crate) fn page_coord_at(spans: &[SectionSpan], idx: u64) -> Option<PageCoord> {
    let pos = spans.partition_point(|s| s.page_offset.saturating_add(s.page_count) <= idx);
    let span = spans.get(pos)?;
    let local = idx.checked_sub(span.page_offset)?;
    if local >= span.page_count {
        return None;
    }
    let start_u64 = local.checked_mul(LIBRARY_PAGE_SIZE as u64)?;
    let start = i64::try_from(start_u64).ok()?;
    Some(PageCoord {
        sid: span.sid,
        section_key: span.section_key,
        start,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn movie(sid: ServerId, rk: &str) -> PmsMovie {
        PmsMovie {
            sid,
            rk: rk.into(),
            title: format!("Item {rk}"),
            art: format!("/art/{rk}"),
            ..Default::default()
        }
    }

    #[test]
    fn build_page_spans_is_o_sections_and_handles_huge_server_counts() {
        let s1 = ServerId::from_raw(1);
        let s2 = ServerId::from_raw(2);
        let (spans, total_pages) =
            build_page_spans(&[(s1, 1, 50), (s1, 2, 0), (s2, 4, 24), (s2, 5, 25)]);
        assert_eq!(total_pages, 6);
        let coords: Vec<PageCoord> = (0..total_pages)
            .map(|i| page_coord_at(&spans, i).unwrap())
            .collect();
        assert_eq!(
            coords,
            vec![
                PageCoord { sid: s1, section_key: 1, start: 0 },
                PageCoord { sid: s1, section_key: 1, start: 24 },
                PageCoord { sid: s1, section_key: 1, start: 48 },
                PageCoord { sid: s2, section_key: 4, start: 0 },
                PageCoord { sid: s2, section_key: 5, start: 0 },
                PageCoord { sid: s2, section_key: 5, start: 24 },
            ]
        );

        // Huge untrusted server totals allocate O(sections) memory instead of O(total / 24).
        let (huge_spans, huge_pages) =
            build_page_spans(&[(s1, 1, 999_999_999_999), (s2, 2, i64::MAX)]);
        assert_eq!(huge_spans.len(), 2);
        assert!(huge_pages > 0 && huge_pages <= FEISTEL_DOMAIN_LIMIT);
        let sample = feistel_permute(0, huge_pages, 42);
        assert!(page_coord_at(&huge_spans, sample).is_some());
    }

    #[test]
    fn feistel_permute_is_exact_bijection_for_every_size() {
        for n in [1u64, 2, 3, 4, 5, 7, 15, 16, 17, 25, 100, 513] {
            let mut seen = HashSet::with_capacity(n as usize);
            for i in 0..n {
                let p = feistel_permute(i, n, 0x1234_5678_9ABC_DEF0 ^ n);
                assert!(p < n, "n={n}: out of range {p}");
                assert!(seen.insert(p), "n={n}: duplicate {p}");
            }
            assert_eq!(seen.len(), n as usize);
        }
    }

    #[test]
    fn library_deck_preserves_unshown_reprobes_at_lap_end_and_recovers_missed_sections() {
        let s1 = ServerId::from_raw(1);
        let mut deck = LibraryDeck::new();
        let mut fx = Vec::new();
        deck.step(
            DeckEvent::SyncScope {
                scope: DeckScope {
                    profile_scope: 1,
                    roster_gen: 1,
                    targets: vec![(s1, 1), (s1, 2)],
                },
            },
            &mut fx,
        );
        assert!(matches!(fx.as_slice(), [DeckEffect::ScopeReset]));
        fx.clear();

        // First fetch emits SpawnProbe.
        deck.step(DeckEvent::RequestFetch { now: 100, seed: 7 }, &mut fx);
        let Some(DeckEffect::SpawnProbe { generation: gen1, .. }) = fx.pop() else {
            panic!("expected SpawnProbe");
        };

        // Section 1 succeeds (2 pages), section 2 fails and is reported as missed.
        let (spans, total_pages) = build_page_spans(&[(s1, 1, 48)]);
        assert_eq!(total_pages, 2);
        deck.step(
            DeckEvent::ProbeCompleted {
                generation: gen1,
                now: 1000,
                spans,
                total_pages,
                lap_seed: 99,
                cursor: 1,
                missed: vec![(s1, 2)],
                items: vec![movie(s1, "1"), movie(s1, "2"), movie(s1, "1")],
            },
            &mut fx,
        );
        let Some(DeckEffect::DeliverItems(first)) = fx.pop() else {
            panic!("expected DeliverItems");
        };
        assert_eq!(first.len(), 2);

        // Viewer wakes after viewing item 1: item 2 is returned unshown and redelivered next idle
        // without spawning a network fetch.
        deck.step(
            DeckEvent::ReturnUnshown {
                items: vec![movie(s1, "2")],
            },
            &mut fx,
        );
        assert!(fx.is_empty());
        deck.step(DeckEvent::RequestFetch { now: 1500, seed: 9 }, &mut fx);
        let Some(DeckEffect::DeliverItems(redelivered)) = fx.pop() else {
            panic!("expected buffered DeliverItems");
        };
        assert_eq!(redelivered.len(), 1);
        assert_eq!(redelivered[0].rk, "2");

        // After missed-section retry backoff elapses, SpawnPage carries retry_missed = [(s1, 2)].
        let retry_now = 1000 + RETRY_BACKOFF_MS;
        deck.step(DeckEvent::RequestFetch { now: retry_now, seed: 11 }, &mut fx);
        let Some(DeckEffect::SpawnPage {
            generation,
            candidates,
            retry_missed,
            ..
        }) = fx.pop()
        else {
            panic!("expected SpawnPage");
        };
        assert_eq!(generation, gen1);
        assert_eq!(candidates.len(), 1);
        assert_eq!(retry_missed, vec![(s1, 2)]);

        // SpawnFailed restores cursor and enters backoff until RETRY_BACKOFF_MS.
        deck.step(
            DeckEvent::SpawnFailed {
                generation: gen1,
                now: retry_now,
            },
            &mut fx,
        );
        deck.step(
            DeckEvent::RequestFetch {
                now: retry_now + RETRY_BACKOFF_MS - 1,
                seed: 13,
            },
            &mut fx,
        );
        assert!(fx.is_empty());

        // After backoff, page succeeds AND recovers section 2 (24 items = 1 page).
        let after_backoff = retry_now + RETRY_BACKOFF_MS;
        deck.step(
            DeckEvent::RequestFetch {
                now: after_backoff,
                seed: 15,
            },
            &mut fx,
        );
        assert!(matches!(fx.pop(), Some(DeckEffect::SpawnPage { .. })));
        deck.step(
            DeckEvent::PageCompleted {
                generation: gen1,
                now: after_backoff + 50,
                consumed: 1,
                recovered_counts: vec![(s1, 2, 24)],
                still_missed: vec![],
                items: vec![movie(s1, "2"), movie(s1, "3")],
            },
            &mut fx,
        );
        let Some(DeckEffect::DeliverItems(second)) = fx.pop() else {
            panic!("expected DeliverItems");
        };
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].rk, "3");

        // Consume all 3 pages of the expanded span set (section 1 + recovered section 2);
        // the next RequestFetch at lap boundary re-probes all targets to discover new additions.
        deck.step(
            DeckEvent::RequestFetch {
                now: after_backoff + 100,
                seed: 17,
            },
            &mut fx,
        );
        let Some(DeckEffect::SpawnPage {
            candidates: expanded,
            retry_missed: no_missed,
            ..
        }) = fx.pop()
        else {
            panic!("expected expanded SpawnPage");
        };
        assert_eq!(expanded.len(), 3);
        assert!(no_missed.is_empty());
        assert!(expanded.iter().any(|c| c.section_key == 2));

        deck.step(
            DeckEvent::PageCompleted {
                generation: gen1,
                now: after_backoff + 200,
                consumed: 3,
                recovered_counts: vec![],
                still_missed: vec![],
                items: vec![movie(s1, "4")],
            },
            &mut fx,
        );
        assert!(matches!(fx.pop(), Some(DeckEffect::DeliverItems(_))));

        // Lap finished (cursor == total_pages): re-probe is paced by RETRY_BACKOFF_MS so a small
        // or 1-title library never spins back-to-back probes.
        let lap_end = after_backoff + 200;
        deck.step(
            DeckEvent::RequestFetch {
                now: lap_end + RETRY_BACKOFF_MS - 1,
                seed: 19,
            },
            &mut fx,
        );
        assert!(fx.is_empty());
        deck.step(
            DeckEvent::RequestFetch {
                now: lap_end + RETRY_BACKOFF_MS,
                seed: 20,
            },
            &mut fx,
        );
        assert!(matches!(
            fx.pop(),
            Some(DeckEffect::SpawnProbe { generation, .. }) if generation == gen1
        ));

        // Scope change emits ScopeReset and bumps generation so stale replies drop.
        deck.step(
            DeckEvent::SyncScope {
                scope: DeckScope {
                    profile_scope: 2,
                    roster_gen: 1,
                    targets: vec![(s1, 1)],
                },
            },
            &mut fx,
        );
        assert!(matches!(fx.as_slice(), [DeckEffect::ScopeReset]));
        fx.clear();

        deck.step(
            DeckEvent::ProbeCompleted {
                generation: gen1,
                now: lap_end + RETRY_BACKOFF_MS + 100,
                spans: vec![],
                total_pages: 0,
                lap_seed: 0,
                cursor: 0,
                missed: vec![],
                items: vec![movie(s1, "5")],
            },
            &mut fx,
        );
        assert!(fx.is_empty());
        deck.step(
            DeckEvent::RequestFetch {
                now: lap_end + RETRY_BACKOFF_MS + 200,
                seed: 21,
            },
            &mut fx,
        );
        assert!(matches!(
            fx.pop(),
            Some(DeckEffect::SpawnProbe { generation, .. }) if generation != gen1
        ));
    }

    #[test]
    fn library_deck_preserves_unshown_during_probe_and_paces_single_title_library() {
        let s1 = ServerId::from_raw(1);
        let mut deck = LibraryDeck::new();
        let mut fx = Vec::new();
        deck.step(
            DeckEvent::SyncScope {
                scope: DeckScope {
                    profile_scope: 1,
                    roster_gen: 1,
                    targets: vec![(s1, 1)],
                },
            },
            &mut fx,
        );
        fx.clear();

        // Single-title library: 1 page total, cursor reaches total_pages on the first probe.
        deck.step(DeckEvent::RequestFetch { now: 100, seed: 1 }, &mut fx);
        let Some(DeckEffect::SpawnProbe { generation: gen1, .. }) = fx.pop() else {
            panic!("expected SpawnProbe");
        };
        let (spans, total_pages) = build_page_spans(&[(s1, 1, 1)]);
        assert_eq!(total_pages, 1);
        deck.step(
            DeckEvent::ProbeCompleted {
                generation: gen1,
                now: 1000,
                spans: spans.clone(),
                total_pages,
                lap_seed: 7,
                cursor: 1,
                missed: vec![],
                items: vec![movie(s1, "solo")],
            },
            &mut fx,
        );
        assert!(matches!(fx.pop(), Some(DeckEffect::DeliverItems(_))));

        // Immediate re-fetch must NOT spin a probe while RETRY_BACKOFF_MS has not elapsed.
        deck.step(
            DeckEvent::RequestFetch {
                now: 1000 + RETRY_BACKOFF_MS - 1,
                seed: 2,
            },
            &mut fx,
        );
        assert!(fx.is_empty());

        // Once RETRY_BACKOFF_MS elapses, the next lap re-probe starts.
        let t_reprobe = 1000 + RETRY_BACKOFF_MS;
        deck.step(
            DeckEvent::RequestFetch {
                now: t_reprobe,
                seed: 3,
            },
            &mut fx,
        );
        assert!(matches!(fx.pop(), Some(DeckEffect::SpawnProbe { .. })));

        // Viewer wakes WHILE Probing is in flight and returns unshown slides: they MUST be
        // preserved across Probing and delivered ahead of the new lap (even if the probe fails).
        deck.step(
            DeckEvent::ReturnUnshown {
                items: vec![movie(s1, "unshown_a"), movie(s1, "unshown_b")],
            },
            &mut fx,
        );
        assert!(fx.is_empty());
        // If probe fails into UnprobedBackoff, unshown items still survive and deliver on next idle.
        deck.step(
            DeckEvent::ProbeCompleted {
                generation: gen1,
                now: t_reprobe + 100,
                spans: vec![],
                total_pages: 0,
                lap_seed: 0,
                cursor: 0,
                missed: vec![(s1, 1)],
                items: vec![],
            },
            &mut fx,
        );
        assert!(fx.is_empty());
        deck.step(
            DeckEvent::RequestFetch {
                now: t_reprobe + 200,
                seed: 4,
            },
            &mut fx,
        );
        let Some(DeckEffect::DeliverItems(preserved)) = fx.pop() else {
            panic!("expected preserved unshown items after probe failure");
        };
        let rks: Vec<&str> = preserved.iter().map(|m| m.rk.as_str()).collect();
        assert_eq!(rks, vec!["unshown_a", "unshown_b"]);
    }
}
