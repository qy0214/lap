//! Paging helpers for the file list queries, split out of `t_sqlite`.
//!
//! They are pure string transformations over the SQL the list builders assemble,
//! so they can be read, reviewed and tested without loading the whole catalog
//! module (audit item M6).

/// The four joins every list query starts with. Kept as a single-line string
/// so [`Self::defer_page_join`] can rebuild the outer (page) query from it.
pub const BASE_FROM: &'static str = "FROM afiles a LEFT JOIN afolders b ON a.folder_id = b.id \
    LEFT JOIN albums c ON b.album_id = c.id \
    LEFT JOIN afiles lpv ON a.live_photo_video_id = lpv.id \
    LEFT JOIN afolders lpf ON lpv.folder_id = lpf.id";

/// True when the predicate list references any table other than `afiles`, so
/// the id-only page query still needs the joins.
pub fn predicates_need_joins(predicates: &str) -> bool {
    let lowered = predicates.to_ascii_lowercase();
    [
        " b.", " c.", " cf.", " t.", " lpv.", " lpf.", " p.", " tg.", " ta.", " f.",
    ]
    .iter()
    .any(|alias| lowered.contains(alias))
}

/// Rewrite `<select> FROM ... ORDER BY <o> LIMIT ? OFFSET ?` into a deferred
/// join, so the rows that get *skipped* never materialise.
///
/// With a plain `OFFSET`, SQLite fetches every skipped row (58 columns, four
/// joins) before it can reach the page: measured on a 406k-row catalog,
/// `OFFSET 300000` cost 3256 ms. The inner `SELECT a.id` is join-free whenever
/// the predicates only touch `afiles`, which turns the skip into a covering
/// index walk (~12 ms); only the rows of the page are then fetched in full.
/// Parameter order is preserved: the outer query carries no placeholders, so
/// filter params, limit, then offset still bind in the same sequence.
pub fn defer_page_join(sql: &str) -> Option<String> {
    const TAIL: &str = " LIMIT ? OFFSET ?";
    const MARK: &str = " FROM afiles a ";
    let tail_at = sql.rfind(TAIL)?;
    let head = &sql[..tail_at];
    let order_at = head.rfind(" ORDER BY ")?;
    let mark_at = head.find(MARK)?;
    if mark_at > order_at {
        return None;
    }
    let select_part = &head[..mark_at];
    if !select_part.trim_start().to_ascii_uppercase().starts_with("SELECT") {
        return None;
    }
    // "FROM afiles a ... [WHERE ...] [GROUP BY ...]" — reused verbatim so the
    // filters (and their parameters) stay in their original order.
    let inner_from = &head[mark_at + 1..];
    let order = &head[order_at..];

    let (predicates, group) = match inner_from.find(" WHERE ") {
        Some(pos) => {
            let rest = &inner_from[pos..];
            match rest.find(" GROUP BY ") {
                Some(g) => (&rest[..g], &rest[g..]),
                None => (rest, ""),
            }
        }
        None => match inner_from.find(" GROUP BY ") {
            Some(g) => ("", &inner_from[g..]),
            None => ("", ""),
        },
    };
    let joins_free = !predicates_need_joins(predicates);
    let inner_select = if joins_free {
        format!("SELECT a.id FROM afiles a{predicates}{group}{order}{TAIL}")
    } else {
        format!("SELECT a.id {inner_from}{order}{TAIL}")
    };
    Some(format!(
        "{select_part} {} WHERE a.id IN ({inner_select}){order}",
        BASE_FROM
    ))
}
