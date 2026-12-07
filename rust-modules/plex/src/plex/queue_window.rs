//! Read the moving window of an existing PlayQueue; never replace or take ownership of it.
use super::client::{Client, QueryBuilder};
use super::timeline::{next_after, PlayQueueResult};
use super::{models::MediaContainer, same_item, QueueRow, ServerId};

fn queue_window_query(id: i64, center: Option<i64>) -> Option<String> {
    if id <= 0 || center.is_some_and(|c| c <= 0) {
        return None;
    }
    // docs/plex-openapi.json: GET /playQueues/{playQueueId}. `center` is an item ID,
    // independent of the server's selected item. `window` is a page size, not a total cap.
    let mut query = QueryBuilder::new(&format!("/playQueues/{id}")).int("own", 0);
    if let Some(center) = center {
        query = query.int("center", center);
    }
    Some(
        query
            .int("window", 50)
            .int("includeBefore", 1)
            .int("includeAfter", 1)
            .build(),
    )
}

fn window_query(id: &str, center: i64) -> Option<String> {
    let id = id.parse::<i64>().ok()?;
    queue_window_query(id, Some(center))
}

fn adopt_query(id: i64) -> Option<String> {
    queue_window_query(id, None)
}

pub(super) struct QueueWindowSnapshot {
    pub version: i64,
    pub total_count: i64,
    pub selected_item_id: i64,
    pub selected_item_offset: i64,
    pub rows: Vec<QueueRow>,
}

pub(super) fn whole_window_counts(
    rows: &[QueueRow],
    pos: usize,
    total_count: i64,
    orig_selected_id: i64,
    selected_offset: i64,
) -> Option<(i64, i64)> {
    if total_count <= 0 {
        return None;
    }
    let whole_offset = (selected_offset >= 0 && orig_selected_id != 0)
        .then(|| {
            rows.iter()
                .position(|row| row.item_id == orig_selected_id)
                .and_then(|orig_pos| {
                    let offset = selected_offset + (pos as i64 - orig_pos as i64);
                    (0 <= offset && offset < total_count).then_some(offset)
                })
        })
        .flatten();
    if let Some(offset) = whole_offset {
        Some((offset, (total_count - offset - 1).max(0)))
    } else if rows.len() as i64 == total_count {
        let offset = pos as i64;
        Some((offset, (total_count - offset - 1).max(0)))
    } else {
        None
    }
}

fn window_snapshot(mc: MediaContainer, id: i64, sid: ServerId) -> Option<QueueWindowSnapshot> {
    if mc.play_queue_id != id {
        return None;
    }
    let version = mc.play_queue_version.max(0);
    let total_count = mc.play_queue_total_count;
    let selected_item_id = mc.play_queue_selected_item_id;
    let selected_item_offset = mc.play_queue_selected_item_offset;
    let rows = mc
        .metadata
        .into_iter()
        .map(|row| QueueRow::of(row, sid))
        .collect();
    Some(QueueWindowSnapshot {
        version,
        total_count,
        selected_item_id,
        selected_item_offset,
        rows,
    })
}

#[cfg(test)]
fn window_rows(mc: MediaContainer, id: i64, sid: ServerId) -> Option<Vec<QueueRow>> {
    window_snapshot(mc, id, sid).map(|snap| snap.rows)
}

fn adopt_result(
    mc: MediaContainer,
    expected_id: i64,
    sid: ServerId,
    rating_key: Option<&str>,
) -> Option<PlayQueueResult> {
    if expected_id <= 0 || mc.play_queue_id != expected_id {
        return None;
    }
    let total_count = mc.play_queue_total_count;
    let selected_offset = mc.play_queue_selected_item_offset;
    let orig_selected_id = mc.play_queue_selected_item_id;
    let target_rk = rating_key.filter(|rk| !rk.is_empty());
    let mut queue = PlayQueueResult::of(mc, sid, target_rk.unwrap_or_default());
    if queue.items.is_empty() {
        return None;
    }
    if let Some(rk) = target_rk {
        if !queue.selects(rk, sid) {
            let pos = queue
                .items
                .iter()
                .position(|row| same_item((row.sid, &row.rk), (sid, rk)))?;
            let item_id = queue.items[pos].item_id;
            let (before, remaining) = whole_window_counts(
                &queue.items,
                pos,
                total_count,
                orig_selected_id,
                selected_offset,
            )
            .unwrap_or((pos as i64, (queue.items.len() - 1 - pos) as i64));
            queue.selected_item_id = item_id;
            queue.remaining = remaining;
            queue.before = before;
            queue.next = next_after(&queue.items, item_id, sid, rk).cloned();
        }
    } else if queue.selected_item_id == 0
        || !queue
            .items
            .iter()
            .any(|row| row.item_id == queue.selected_item_id)
    {
        return None;
    }
    Some(queue)
}

impl Client {
    pub(super) fn play_queue_window_snapshot(
        &self,
        id: &str,
        center: i64,
    ) -> Option<QueueWindowSnapshot> {
        let id_num = id.parse::<i64>().ok()?;
        crate::alt!(b => window_snapshot(b.play_queue_window(id, center)?, id_num, self.id()));
        let query = window_query(id, center)?;
        let mc = self.get_json(&query)?;
        window_snapshot(mc, id_num, self.id())
    }

    /// GET the moving window and `playQueueVersion` of an existing queue around `center`,
    /// without transferring ownership (`own=0`) or changing the selected item.
    pub fn play_queue_window_with_version(
        &self,
        id: &str,
        center: i64,
    ) -> Option<(i64, Vec<QueueRow>)> {
        self.play_queue_window_snapshot(id, center)
            .map(|snap| (snap.version, snap.rows))
    }

    /// GET the existing queue around an item, without transferring ownership or changing the
    /// selected item. The caller validates that the requested identity exists in the response.
    pub fn play_queue_window(&self, id: &str, center: i64) -> Option<Vec<QueueRow>> {
        self.play_queue_window_with_version(id, center)
            .map(|(_, rows)| rows)
    }

    /// Adopt an existing server-side PlayQueue (from a Companion `playMedia` `containerKey`)
    /// without mutating ownership (`own=0`), completing predecessor rows if the window starts on
    /// the selected item.
    pub fn adopt_play_queue(&self, id: i64, rating_key: Option<&str>) -> Option<PlayQueueResult> {
        let query = adopt_query(id)?;
        let queue = adopt_result(self.get_json(&query)?, id, self.id(), rating_key)?;
        Some(self.complete_around_selected(queue))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_window_queue_window_uses_item_identity_and_does_not_take_ownership() {
        let query = window_query("7", 12).unwrap();
        assert_eq!(
            query,
            "/playQueues/7?own=0&center=12&window=50&includeBefore=1&includeAfter=1"
        );
        assert!(window_query("7/other", 12).is_none());
        assert!(window_query("7", 0).is_none());
        let mc: super::super::models::Envelope = serde_json::from_str(
            r#"{"MediaContainer":{
            "playQueueID":7,"playQueueSelectedItemID":11,"Metadata":[
            {"playQueueItemID":11,"ratingKey":"same","type":"episode"},
            {"playQueueItemID":12,"ratingKey":"same","type":"episode"},
            {"playQueueItemID":13,"ratingKey":"third","type":"episode"}]}}"#,
        )
        .unwrap();
        let sid = ServerId::from_raw(2);
        let rows = window_rows(mc.media_container, 7, sid).unwrap();
        assert_eq!(
            rows.iter().map(|r| r.item_id).collect::<Vec<_>>(),
            vec![11, 12, 13]
        );
        assert!(rows.iter().all(|r| r.sid == sid));
        assert!(window_rows(MediaContainer::default(), 7, sid).is_none());
    }

    #[test]
    fn adopt_play_queue_builds_non_owning_query_and_parses_version() {
        assert_eq!(
            adopt_query(42).as_deref(),
            Some("/playQueues/42?own=0&window=50&includeBefore=1&includeAfter=1")
        );
        assert!(adopt_query(0).is_none());
        assert!(adopt_query(-5).is_none());

        let body = r#"{"MediaContainer":{
            "playQueueID":42,"playQueueVersion":7,"playQueueSelectedItemID":7002,
            "playQueueSelectedItemOffset":1,"playQueueTotalCount":4,"Metadata":[
            {"playQueueItemID":7001,"ratingKey":"101","type":"episode"},
            {"playQueueItemID":7002,"ratingKey":"102","type":"episode"},
            {"playQueueItemID":7003,"ratingKey":"103","type":"episode"}]}}"#;
        let parse = || {
            serde_json::from_str::<super::super::models::Envelope>(body)
                .unwrap()
                .media_container
        };
        let sid = ServerId::from_raw(2);
        let q = adopt_result(parse(), 42, sid, Some("102")).unwrap();
        assert_eq!((q.id, q.version, q.selected_item_id, q.remaining), (42, 7, 7002, 2));
        assert_eq!(q.next.as_ref().map(|r| r.rk.as_str()), Some("103"));

        // Re-selects requested ratingKey when present at another queue row, keeping whole-queue remaining/next.
        let reselected = adopt_result(parse(), 42, sid, Some("101")).unwrap();
        assert_eq!((reselected.selected_item_id, reselected.remaining), (7001, 3));
        assert_eq!(reselected.next.as_ref().map(|r| r.rk.as_str()), Some("102"));
        assert!(!reselected.needs_window_completion());

        let trailing = adopt_result(parse(), 42, sid, Some("103")).unwrap();
        assert_eq!((trailing.selected_item_id, trailing.remaining), (7003, 1));
        assert!(trailing.next.is_none());
        assert!(trailing.needs_window_completion());

        // Refuses mismatched queue ID or missing ratingKey.
        assert!(adopt_result(parse(), 99, sid, Some("102")).is_none());
        assert!(adopt_result(parse(), 42, sid, Some("999")).is_none());

        // Accepts no explicit ratingKey when playQueueSelectedItemID identifies a row.
        let by_selected = adopt_result(parse(), 42, sid, None).unwrap();
        assert_eq!(by_selected.selected_item_id, 7002);
    }
}
