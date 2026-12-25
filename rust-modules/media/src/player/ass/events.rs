//! The events of an embedded track, as the store keeps them ([`EventLog`]) and as a renderer reads
//! them ([`Events`], an immutable snapshot).
//!
//! Both hold the same shared chunks: appending a packet copies at most one of them (`CHUNK_EVENTS`),
//! retiring rewrites the ones the deadline reaches, and a snapshot copies none. An event keeps the sequence number it arrived under, and retirement is a
//! deadline: everything that ends before it goes, which is exactly what libass's own prune drops. What
//! turns one snapshot into a later one is therefore two numbers ([`Events::appended_to`]), and a
//! renderer that applies them holds the same events as the snapshot, whichever snapshots it skipped.
//! Any other removal starts a new layout, which a renderer has to load whole.
use super::Event;
use std::sync::Arc;

/// Events in one chunk: the most an append copies when the last chunk is shared with a snapshot.
const CHUNK_EVENTS: usize = 128;

#[derive(Clone, Debug)]
struct Entry {
    seq: u64,
    event: Event,
}

#[derive(Clone, Debug)]
struct Chunk {
    entries: Vec<Entry>,
    /// The earliest end among them, so a deadline looks only into the chunks it reaches.
    earliest_end_ms: i64,
}

impl Chunk {
    fn new() -> Self {
        Self { entries: Vec::with_capacity(CHUNK_EVENTS), earliest_end_ms: i64::MAX }
    }

    fn push(&mut self, entry: Entry) {
        self.earliest_end_ms = self.earliest_end_ms.min(entry.event.end_ms());
        self.entries.push(entry);
    }
}

/// What a log and its snapshots are compared by.
#[derive(Clone, Copy, Debug, Default)]
struct Extent {
    /// Process-unique. Within one layout events are only appended, and retired by deadline.
    layout_epoch: u64,
    next_seq: u64,
    /// Every event that was held when this deadline was set and ended before it is gone. It only
    /// rises within a layout. An event that arrives later and ends before it stays until the next one.
    pruned_before_ms: i64,
    len: usize,
    bytes: usize,
}

/// An immutable snapshot of a track's events, in arrival order. The default holds none.
#[derive(Clone, Debug, Default)]
pub struct Events {
    chunks: Arc<[Arc<Chunk>]>,
    extent: Extent,
}

/// How a renderer that holds an earlier snapshot reaches a later one: prune, then append.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Append {
    /// Drop what ends before this; `None` when nothing was retired in between.
    pub prune_before_ms: Option<i64>,
    /// Then add the events from this sequence number on ([`Events::from_seq`]).
    pub from_seq: u64,
}

impl Events {
    pub fn len(&self) -> usize {
        self.extent.len
    }

    pub fn is_empty(&self) -> bool {
        self.extent.len == 0
    }

    /// The payload bytes of every event together.
    pub fn bytes(&self) -> usize {
        self.extent.bytes
    }

    pub fn iter(&self) -> impl Iterator<Item = &Event> {
        entries(&self.chunks).map(|entry| &entry.event)
    }

    pub fn first(&self) -> Option<&Event> {
        self.iter().next()
    }

    /// The events that arrived under `seq` or later. 0 is all of them.
    pub fn from_seq(&self, seq: u64) -> impl Iterator<Item = &Event> {
        let first = self.chunks.partition_point(|c| c.entries.last().is_none_or(|e| e.seq < seq));
        entries(&self.chunks[first..]).skip_while(move |e| e.seq < seq).map(|entry| &entry.event)
    }

    /// How `old` becomes this snapshot, or `None` when it is of another layout or a later one.
    pub fn appended_to(&self, old: &Events) -> Option<Append> {
        let (new, old) = (self.extent, old.extent);
        (new.layout_epoch == old.layout_epoch && new.next_seq >= old.next_seq).then_some(Append {
            prune_before_ms: (new.pruned_before_ms > old.pruned_before_ms).then_some(new.pruned_before_ms),
            from_seq: old.next_seq,
        })
    }
}

impl From<Vec<Event>> for Events {
    fn from(events: Vec<Event>) -> Self {
        events.into_iter().collect::<EventLog>().snapshot()
    }
}

fn entries(chunks: &[Arc<Chunk>]) -> impl Iterator<Item = &Entry> {
    chunks.iter().flat_map(|chunk| &chunk.entries)
}

/// The events the store holds for one track, in arrival order.
#[derive(Clone, Debug)]
pub struct EventLog {
    chunks: Vec<Arc<Chunk>>,
    extent: Extent,
}

impl Default for EventLog {
    fn default() -> Self {
        Self { chunks: Vec::new(), extent: Extent::new_layout() }
    }
}

impl Extent {
    fn new_layout() -> Self {
        Self { layout_epoch: super::next_source_id(), pruned_before_ms: i64::MIN, ..Self::default() }
    }
}

impl EventLog {
    pub fn len(&self) -> usize {
        self.extent.len
    }

    pub fn bytes(&self) -> usize {
        self.extent.bytes
    }

    pub fn iter(&self) -> impl Iterator<Item = &Event> {
        entries(&self.chunks).map(|entry| &entry.event)
    }

    /// The deadline of this layout: only a later one retires anything ([`EventLog::retire_before`]).
    pub fn pruned_before_ms(&self) -> i64 {
        self.extent.pruned_before_ms
    }

    pub fn snapshot(&self) -> Events {
        Events { chunks: self.chunks.as_slice().into(), extent: self.extent }
    }

    pub fn push(&mut self, event: Event) {
        let seq = self.extent.next_seq;
        self.extent.next_seq += 1;
        self.insert(Entry { seq, event });
    }

    fn insert(&mut self, entry: Entry) {
        self.extent.len += 1;
        self.extent.bytes += entry.event.payload.len();
        match self.chunks.last_mut().filter(|chunk| chunk.entries.len() < CHUNK_EVENTS) {
            // copied only while a snapshot shares it
            Some(last) => Arc::make_mut(last).push(entry),
            None => {
                let mut chunk = Chunk::new();
                chunk.push(entry);
                self.chunks.push(Arc::new(chunk));
            }
        }
    }

    /// Retire every event that ends before `deadline_ms`, and return them. A renderer follows by pruning
    /// at the same deadline. One that is not past the last (`pruned_before_ms`) retires nothing.
    pub fn retire_before(&mut self, deadline_ms: i64) -> Vec<Event> {
        let mut retired = Vec::new();
        if deadline_ms <= self.extent.pruned_before_ms {
            return retired;
        }
        for chunk in self.chunks.iter_mut().filter(|chunk| chunk.earliest_end_ms < deadline_ms) {
            let mut kept = Chunk::new();
            for entry in &chunk.entries {
                if entry.event.end_ms() < deadline_ms {
                    retired.push(entry.event.clone());
                } else {
                    kept.push(entry.clone());
                }
            }
            *chunk = Arc::new(kept);
        }
        if retired.is_empty() {
            return retired;
        }
        self.extent.pruned_before_ms = deadline_ms;
        self.extent.len -= retired.len();
        self.extent.bytes -= retired.iter().map(|e| e.payload.len()).sum::<usize>();
        self.chunks.retain(|chunk| !chunk.entries.is_empty());
        // Long events outlive the lines around them and leave their chunks nearly empty.
        if self.chunks.len() > 8 + 2 * self.extent.len.div_ceil(CHUNK_EVENTS) {
            self.repack();
        }
        retired
    }

    /// Start a new layout with the same events: a new timeline, on which the playhead can be behind the
    /// last deadline. A renderer that held the old layout has to load the track again.
    pub fn restart(&mut self) {
        let Extent { layout_epoch, pruned_before_ms, .. } = Extent::new_layout();
        self.extent = Extent { layout_epoch, pruned_before_ms, ..self.extent };
    }

    /// Move the events into full chunks. Their sequence numbers stay, so the layout does too.
    fn repack(&mut self) {
        let chunks = std::mem::take(&mut self.chunks);
        (self.extent.len, self.extent.bytes) = (0, 0);
        for entry in entries(&chunks) {
            self.insert(entry.clone());
        }
    }

    /// Retire the events marked in `retire` (one flag per event, in order), and return them. No deadline
    /// says which went, so this is a new layout.
    pub fn cut(&mut self, retire: &[bool]) -> Vec<Event> {
        let mut retired = Vec::new();
        let old = std::mem::take(self);
        for (event, &gone) in old.iter().zip(retire) {
            if gone {
                retired.push(event.clone());
            } else {
                self.push(event.clone());
            }
        }
        retired
    }

    /// Hold exactly `events`. The layout is kept when they are what is held, less what ends before
    /// all of them, with new ones after it.
    pub fn replace(&mut self, events: Vec<Event>) {
        let deadline_ms = events.iter().map(Event::end_ms).min().unwrap_or(i64::MAX);
        let kept = self.iter().filter(|e| e.end_ms() >= deadline_ms).count();
        let prefix = kept <= events.len() && self.iter().filter(|e| e.end_ms() >= deadline_ms).eq(&events[..kept]);
        if !prefix || (kept < self.len() && deadline_ms <= self.extent.pruned_before_ms) {
            *self = events.into_iter().collect();
            return;
        }
        self.retire_before(deadline_ms);
        for event in events.into_iter().skip(kept) {
            self.push(event);
        }
    }
}

impl FromIterator<Event> for EventLog {
    fn from_iter<I: IntoIterator<Item = Event>>(events: I) -> Self {
        let mut log = Self::default();
        for event in events {
            log.push(event);
        }
        log
    }
}

#[cfg(test)]
#[path = "events_tests.rs"]
mod tests;
